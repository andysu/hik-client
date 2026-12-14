package isapi

import (
	"bytes"
	"context"
	"crypto/tls"
	"encoding/xml"
	"errors"
	"fmt"
	"io"
	"log"
	"net/http"
	"sort"
	"strconv"
	"strings"
	"sync/atomic"
	"time"

	"github.com/andysu/hik-client/internal/model"
	"github.com/google/uuid"
)

// ErrUnauthorized is returned when device credentials are rejected.
var ErrUnauthorized = errors.New("isapi unauthorized")

// DeviceInfo holds basic metadata returned by /ISAPI/System/deviceInfo.
type DeviceInfo struct {
	DeviceName      string `xml:"deviceName" json:"device_name"`
	DeviceID        string `xml:"deviceID" json:"device_id"`
	Model           string `xml:"model" json:"model"`
	SerialNumber    string `xml:"serialNumber" json:"serial_number"`
	FirmwareVersion string `xml:"firmwareVersion" json:"firmware_version"`
	DeviceType      string `xml:"deviceType" json:"device_type"`
}

// RecordingSegment represents a matched recording interval from ContentMgmt/search.
type RecordingSegment struct {
	TrackID     int    `json:"track_id"`
	StartTime   string `json:"start_time"`
	EndTime     string `json:"end_time"`
	PlaybackURI string `json:"playback_uri"`
	ContentType string `json:"content_type,omitempty"`
}

// Client communicates with a Hikvision DVR/NVR/IPC over ISAPI.
type Client struct {
	device     model.Device
	httpClient *http.Client
	nonceCount atomic.Int64
}

// NewClient creates an ISAPI client for the given device.
func NewClient(device model.Device) *Client {
	transport := &http.Transport{
		TLSClientConfig: &tls.Config{InsecureSkipVerify: true}, // Local DVRs often use self-signed certificates.
	}
	return &Client{
		device: device,
		httpClient: &http.Client{
			Timeout:   15 * time.Second,
			Transport: transport,
		},
	}
}

func (c *Client) baseURL() string {
	scheme := "http"
	if c.device.UseHTTPS {
		scheme = "https"
	}
	return fmt.Sprintf("%s://%s:%d", scheme, c.device.Host, c.device.HTTPPort)
}

func (c *Client) doRequest(ctx context.Context, method, path string, body []byte, contentType string) (*http.Response, error) {
	fullURL := c.baseURL() + path

	makeReq := func(authHeader string) (*http.Request, error) {
		var r io.Reader
		if len(body) > 0 {
			r = bytes.NewReader(body)
		}
		req, err := http.NewRequestWithContext(ctx, method, fullURL, r)
		if err != nil {
			return nil, err
		}
		if contentType != "" {
			req.Header.Set("Content-Type", contentType)
		}
		if authHeader != "" {
			req.Header.Set("Authorization", authHeader)
		}
		return req, nil
	}

	req, err := makeReq("")
	if err != nil {
		return nil, err
	}
	resp, err := c.httpClient.Do(req)
	if err != nil {
		return nil, err
	}
	if resp.StatusCode != http.StatusUnauthorized {
		return resp, nil
	}

	wwwAuth := resp.Header.Get("WWW-Authenticate")
	drainAndClose(resp)

	var authHeader string
	if ch, ok := parseDigestChallenge(wwwAuth); ok {
		nc := int(c.nonceCount.Add(1))
		authHeader, err = buildDigestAuthHeader(method, path, c.device.Username, c.device.Password, ch, nc)
		if err != nil {
			return nil, err
		}
	} else if isBasicChallenge(wwwAuth) {
		authHeader = buildBasicAuthHeader(c.device.Username, c.device.Password)
	} else {
		return nil, ErrUnauthorized
	}

	authReq, err := makeReq(authHeader)
	if err != nil {
		return nil, err
	}
	authResp, err := c.httpClient.Do(authReq)
	if err != nil {
		return nil, err
	}
	if authResp.StatusCode == http.StatusUnauthorized {
		drainAndClose(authResp)
		return nil, ErrUnauthorized
	}
	return authResp, nil
}

func (c *Client) doXML(ctx context.Context, method, path string, reqBody []byte, dst any) (int, error) {
	contentType := ""
	if len(reqBody) > 0 {
		contentType = "application/xml"
	}
	resp, err := c.doRequest(ctx, method, path, reqBody, contentType)
	if err != nil {
		return 0, err
	}
	defer resp.Body.Close()

	raw, err := io.ReadAll(io.LimitReader(resp.Body, 4<<20))
	if err != nil {
		return resp.StatusCode, fmt.Errorf("read response: %w", err)
	}
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return resp.StatusCode, fmt.Errorf("isapi %s %s returned status %d: %s", method, path, resp.StatusCode, strings.TrimSpace(string(raw)))
	}
	if dst != nil && len(raw) > 0 {
		if err := xml.Unmarshal(raw, dst); err != nil {
			return resp.StatusCode, fmt.Errorf("decode xml from %s: %w", path, err)
		}
	}
	return resp.StatusCode, nil
}

// GetDeviceInfo fetches /ISAPI/System/deviceInfo.
func (c *Client) GetDeviceInfo(ctx context.Context) (DeviceInfo, error) {
	var info DeviceInfo
	if _, err := c.doXML(ctx, http.MethodGet, "/ISAPI/System/deviceInfo", nil, &info); err != nil {
		return DeviceInfo{}, err
	}
	return info, nil
}

type videoInputChannelListXML struct {
	Channels []struct {
		ID      int    `xml:"id"`
		Name    string `xml:"name"`
		Enabled *bool  `xml:"videoInputEnabled"`
		AltEn   *bool  `xml:"enabled"`
	} `xml:"VideoInputChannel"`
}

type inputProxyChannelListXML struct {
	Channels []struct {
		ID      int    `xml:"id"`
		Name    string `xml:"name"`
		Enabled *bool  `xml:"enable"`
	} `xml:"InputProxyChannel"`
}

type streamingChannelListXML struct {
	Channels []struct {
		ID      int    `xml:"id"`
		Name    string `xml:"channelName"`
		Enabled *bool  `xml:"enabled"`
	} `xml:"StreamingChannel"`
}

// ListChannels queries analog/TVI inputs, IP proxy channels, and falls back to Streaming/channels.
func (c *Client) ListChannels(ctx context.Context) ([]model.Channel, error) {
	byNo := make(map[int]model.Channel)

	// 1. Analog / TVI channels (DVR like DS-7216HUHI-K2, DS-7116HQHI)
	var analog videoInputChannelListXML
	status, err := c.doXML(ctx, http.MethodGet, "/ISAPI/System/Video/inputs/channels", nil, &analog)
	if err == nil {
		for _, ch := range analog.Channels {
			if ch.ID <= 0 {
				continue
			}
			enabled := true
			if ch.Enabled != nil {
				enabled = *ch.Enabled
			} else if ch.AltEn != nil {
				enabled = *ch.AltEn
			}
			name := strings.TrimSpace(ch.Name)
			if name == "" {
				name = fmt.Sprintf("Camera %d", ch.ID)
			}
			byNo[ch.ID] = model.Channel{
				DeviceID:     c.device.ID,
				ChannelNo:    ch.ID,
				Name:         name,
				Enabled:      enabled,
				MainStreamID: ch.ID*100 + 1,
				SubStreamID:  ch.ID*100 + 2,
			}
		}
	} else if status != http.StatusNotFound && status != http.StatusForbidden && errors.Is(err, ErrUnauthorized) {
		return nil, err
	}

	// 2. IP proxy channels (NVR and hybrid DVR)
	var ipProxy inputProxyChannelListXML
	status, err = c.doXML(ctx, http.MethodGet, "/ISAPI/ContentMgmt/InputProxy/channels", nil, &ipProxy)
	if err == nil {
		for _, ch := range ipProxy.Channels {
			if ch.ID <= 0 {
				continue
			}
			enabled := true
			if ch.Enabled != nil {
				enabled = *ch.Enabled
			}
			name := strings.TrimSpace(ch.Name)
			if name == "" {
				name = fmt.Sprintf("IP Camera %d", ch.ID)
			}
			byNo[ch.ID] = model.Channel{
				DeviceID:     c.device.ID,
				ChannelNo:    ch.ID,
				Name:         name,
				Enabled:      enabled,
				MainStreamID: ch.ID*100 + 1,
				SubStreamID:  ch.ID*100 + 2,
			}
		}
	} else if status != http.StatusNotFound && status != http.StatusForbidden && errors.Is(err, ErrUnauthorized) {
		return nil, err
	}

	// 3. Fallback to Streaming/channels if both above returned nothing
	if len(byNo) == 0 {
		var streaming streamingChannelListXML
		if _, err := c.doXML(ctx, http.MethodGet, "/ISAPI/Streaming/channels", nil, &streaming); err != nil {
			return nil, err
		}
		for _, sc := range streaming.Channels {
			if sc.ID < 100 {
				continue
			}
			chNo := sc.ID / 100
			streamType := sc.ID % 100
			if streamType != 1 && streamType != 2 {
				continue
			}
			existing, exists := byNo[chNo]
			if !exists {
				name := strings.TrimSpace(sc.Name)
				if name == "" {
					name = fmt.Sprintf("Camera %d", chNo)
				}
				enabled := true
				if sc.Enabled != nil {
					enabled = *sc.Enabled
				}
				existing = model.Channel{
					DeviceID:     c.device.ID,
					ChannelNo:    chNo,
					Name:         name,
					Enabled:      enabled,
					MainStreamID: chNo*100 + 1,
					SubStreamID:  chNo*100 + 2,
				}
			}
			byNo[chNo] = existing
		}
	}

	channels := make([]model.Channel, 0, len(byNo))
	for _, ch := range byNo {
		channels = append(channels, ch)
	}
	sort.Slice(channels, func(i, j int) bool {
		return channels[i].ChannelNo < channels[j].ChannelNo
	})
	return channels, nil
}

type cmSearchResultXML struct {
	ResponseStatusStrg string `xml:"responseStatusStrg"`
	NumOfMatches       int    `xml:"numOfMatches"`
	MatchList          struct {
		Items []struct {
			TrackID  int `xml:"trackID"`
			TimeSpan struct {
				StartTime string `xml:"startTime"`
				EndTime   string `xml:"endTime"`
			} `xml:"timeSpan"`
			MediaSegmentDescriptor struct {
				ContentType string `xml:"contentType"`
				PlaybackURI string `xml:"playbackURI"`
			} `xml:"mediaSegmentDescriptor"`
		} `xml:"searchMatchItem"`
	} `xml:"matchList"`
}

// SearchRecordings queries /ISAPI/ContentMgmt/search for recorded segments on channelNo.
func (c *Client) SearchRecordings(ctx context.Context, channelNo int, start, end time.Time) ([]RecordingSegment, error) {
	if channelNo <= 0 {
		return nil, errors.New("channelNo must be positive")
	}
	if !end.After(start) {
		return nil, errors.New("end time must be after start time")
	}

	trackID := channelNo*100 + 1
	startStr := start.UTC().Format("2006-01-02T15:04:05Z")
	endStr := end.UTC().Format("2006-01-02T15:04:05Z")

	all := make([]RecordingSegment, 0)
	position := 0
	const pageSize = 40
	const maxPages = 50
	searchID := uuid.NewString()

	for page := 0; page < maxPages; page++ {
		reqXML := fmt.Sprintf(`<?xml version="1.0" encoding="utf-8"?>
<CMSearchDescription>
  <searchID>%s</searchID>
  <trackList>
    <trackID>%d</trackID>
  </trackList>
  <timeSpanList>
    <timeSpan>
      <startTime>%s</startTime>
      <endTime>%s</endTime>
    </timeSpan>
  </timeSpanList>
  <maxResults>%d</maxResults>
  <searchResultPostion>%d</searchResultPostion>
  <metadataList>
    <metadataDescriptor>//recordType.meta.std-cgi.com</metadataDescriptor>
  </metadataList>
</CMSearchDescription>`, searchID, trackID, startStr, endStr, pageSize, position)

		var res cmSearchResultXML
		log.Printf("[isapi] search device=%s track=%d page=%d pos=%d range=%s..%s",
			c.device.Host, trackID, page, position, startStr, endStr)
		status, err := c.doXML(ctx, http.MethodPost, "/ISAPI/ContentMgmt/search", []byte(reqXML), &res)
		if err != nil && page == 0 && status == http.StatusInternalServerError {
			log.Printf("[isapi] search retry after 500 device=%s track=%d: %v", c.device.Host, trackID, err)
			select {
			case <-time.After(250 * time.Millisecond):
				status, err = c.doXML(ctx, http.MethodPost, "/ISAPI/ContentMgmt/search", []byte(reqXML), &res)
			case <-ctx.Done():
				return nil, ctx.Err()
			}
		}
		if err != nil {
			log.Printf("[isapi] search error device=%s track=%d page=%d status=%d: %v",
				c.device.Host, trackID, page, status, err)
			if len(all) > 0 {
				return all, nil
			}
			if status == http.StatusInternalServerError && strings.Contains(err.Error(), "deviceError") {
				log.Printf("[isapi] search treating deviceError as empty archive for device=%s track=%d", c.device.Host, trackID)
				return all, nil
			}
			return nil, err
		}
		log.Printf("[isapi] search ok device=%s track=%d page=%d statusStr=%s matches=%d items=%d",
			c.device.Host, trackID, page, res.ResponseStatusStrg, res.NumOfMatches, len(res.MatchList.Items))

		for _, item := range res.MatchList.Items {
			all = append(all, RecordingSegment{
				TrackID:     item.TrackID,
				StartTime:   item.TimeSpan.StartTime,
				EndTime:     item.TimeSpan.EndTime,
				PlaybackURI: item.MediaSegmentDescriptor.PlaybackURI,
				ContentType: item.MediaSegmentDescriptor.ContentType,
			})
		}

		if !strings.EqualFold(res.ResponseStatusStrg, "MORE") || len(res.MatchList.Items) == 0 {
			break
		}
		position += len(res.MatchList.Items)
	}

	return all, nil
}

// DownloadRecording streams a recording clip from /ISAPI/ContentMgmt/download.
// Caller is responsible for closing the returned io.ReadCloser.
func (c *Client) DownloadRecording(ctx context.Context, playbackURI string) (io.ReadCloser, string, error) {
	playbackURI = strings.TrimSpace(playbackURI)
	if playbackURI == "" {
		return nil, "", errors.New("playbackURI is required")
	}

	var buf bytes.Buffer
	buf.WriteString(`<?xml version="1.0" encoding="utf-8"?><downloadRequest><playbackURI>`)
	if err := xml.EscapeText(&buf, []byte(playbackURI)); err != nil {
		return nil, "", err
	}
	buf.WriteString(`</playbackURI></downloadRequest>`)

	resp, err := c.doRequest(ctx, http.MethodPost, "/ISAPI/ContentMgmt/download", buf.Bytes(), "application/xml")
	if err != nil {
		return nil, "", err
	}
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		defer resp.Body.Close()
		raw, _ := io.ReadAll(io.LimitReader(resp.Body, 4096))
		return nil, "", fmt.Errorf("download returned status %d: %s", resp.StatusCode, strings.TrimSpace(string(raw)))
	}
	return resp.Body, resp.Header.Get("Content-Type"), nil
}

// ControlPTZ sends continuous pan/tilt/zoom values (-100..100) to /ISAPI/PTZCtrl/channels/{ch}/continuous.
func (c *Client) ControlPTZ(ctx context.Context, channelNo int, pan, tilt, zoom int) error {
	if channelNo <= 0 {
		return errors.New("channelNo must be positive")
	}
	payload := fmt.Sprintf(`<?xml version="1.0" encoding="UTF-8"?>
<PTZData>
  <pan>%s</pan>
  <tilt>%s</tilt>
  <zoom>%s</zoom>
</PTZData>`, strconv.Itoa(clampPTZ(pan)), strconv.Itoa(clampPTZ(tilt)), strconv.Itoa(clampPTZ(zoom)))

	path := fmt.Sprintf("/ISAPI/PTZCtrl/channels/%d/continuous", channelNo)
	_, err := c.doXML(ctx, http.MethodPut, path, []byte(payload), nil)
	return err
}

func clampPTZ(v int) int {
	if v < -100 {
		return -100
	}
	if v > 100 {
		return 100
	}
	return v
}

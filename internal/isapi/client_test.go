package isapi

import (
	"context"
	"crypto/md5"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/andysu/hik-client/internal/model"
)

func md5Hex(s string) string {
	sum := md5.Sum([]byte(s))
	return hex.EncodeToString(sum[:])
}

func newMockHikServer(t *testing.T, expectedUser, expectedPass string) (*httptest.Server, model.Device) {
	t.Helper()
	const realm = "Hikvision"
	const nonce = "dcd98b7102dd2f0e8b11d0f600bfb0c093"

	searchCalls := 0
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		auth := r.Header.Get("Authorization")
		if auth == "" {
			w.Header().Set("WWW-Authenticate", fmt.Sprintf(`Digest realm="%s", qop="auth", nonce="%s", opaque="5ccc069c403ebaf9f0171e9517f40e41"`, realm, nonce))
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		ch, ok := parseDigestChallenge(auth)
		if !ok || ch.Nonce != nonce {
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		// Verify digest response
		ha1 := md5Hex(expectedUser + ":" + realm + ":" + expectedPass)
		ha2 := md5Hex(r.Method + ":" + r.URL.RequestURI())
		// Extract cnonce, nc, response from header
		params := make(map[string]string)
		for _, p := range splitAuthParams(auth[len("Digest "):]) {
			kv := strings.SplitN(p, "=", 2)
			if len(kv) == 2 {
				params[strings.ToLower(strings.TrimSpace(kv[0]))] = strings.Trim(strings.TrimSpace(kv[1]), `"`)
			}
		}
		expectedResp := md5Hex(fmt.Sprintf("%s:%s:%s:%s:%s:%s", ha1, nonce, params["nc"], params["cnonce"], params["qop"], ha2))
		if params["username"] != expectedUser || params["response"] != expectedResp {
			w.WriteHeader(http.StatusUnauthorized)
			return
		}

		w.Header().Set("Content-Type", "application/xml")
		switch {
		case r.Method == http.MethodGet && r.URL.Path == "/ISAPI/System/deviceInfo":
			_, _ = io.WriteString(w, `<?xml version="1.0" encoding="UTF-8"?>
<DeviceInfo xmlns="http://www.hikvision.com/ver20/XMLSchema">
  <deviceName>DVR-Office</deviceName>
  <deviceID>12345</deviceID>
  <model>DS-7216HUHI-K2</model>
  <serialNumber>DS-7216HUHI-K220190101AAWR123456789</serialNumber>
  <firmwareVersion>V4.21.005</firmwareVersion>
  <deviceType>DVR</deviceType>
</DeviceInfo>`)

		case r.Method == http.MethodGet && r.URL.Path == "/ISAPI/System/Video/inputs/channels":
			_, _ = io.WriteString(w, `<VideoInputChannelList>
  <VideoInputChannel><id>1</id><name>Entrance</name><videoInputEnabled>true</videoInputEnabled></VideoInputChannel>
  <VideoInputChannel><id>2</id><name>Parking</name><videoInputEnabled>false</videoInputEnabled></VideoInputChannel>
</VideoInputChannelList>`)

		case r.Method == http.MethodGet && r.URL.Path == "/ISAPI/ContentMgmt/InputProxy/channels":
			_, _ = io.WriteString(w, `<InputProxyChannelList>
  <InputProxyChannel><id>17</id><name>Gate IP</name><enable>true</enable></InputProxyChannel>
</InputProxyChannelList>`)

		case r.Method == http.MethodPost && r.URL.Path == "/ISAPI/ContentMgmt/search":
			rawReq, _ := io.ReadAll(r.Body)
			if !strings.Contains(string(rawReq), "<trackList>") {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			searchCalls++
			if searchCalls == 1 {
				_, _ = io.WriteString(w, `<CMSearchResult>
  <responseStatusStrg>MORE</responseStatusStrg>
  <numOfMatches>1</numOfMatches>
  <matchList>
    <searchMatchItem>
      <trackID>101</trackID>
      <timeSpan><startTime>2026-12-14T08:00:00Z</startTime><endTime>2026-12-14T09:00:00Z</endTime></timeSpan>
      <mediaSegmentDescriptor><contentType>video</contentType><playbackURI>rtsp://192.168.1.10/Streaming/tracks/101?starttime=20261214T080000Z&amp;endtime=20261214T090000Z</playbackURI></mediaSegmentDescriptor>
    </searchMatchItem>
  </matchList>
</CMSearchResult>`)
			} else {
				_, _ = io.WriteString(w, `<CMSearchResult>
  <responseStatusStrg>OK</responseStatusStrg>
  <numOfMatches>1</numOfMatches>
  <matchList>
    <searchMatchItem>
      <trackID>101</trackID>
      <timeSpan><startTime>2026-12-14T09:00:00Z</startTime><endTime>2026-12-14T10:00:00Z</endTime></timeSpan>
      <mediaSegmentDescriptor><contentType>video</contentType><playbackURI>rtsp://192.168.1.10/Streaming/tracks/101?starttime=20261214T090000Z&amp;endtime=20261214T100000Z</playbackURI></mediaSegmentDescriptor>
    </searchMatchItem>
  </matchList>
</CMSearchResult>`)
			}

		case r.Method == http.MethodPut && r.URL.Path == "/ISAPI/PTZCtrl/channels/1/continuous":
			raw, _ := io.ReadAll(r.Body)
			if !strings.Contains(string(raw), "<pan>100</pan>") {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			_, _ = io.WriteString(w, `<ResponseStatus><statusCode>1</statusCode><statusString>OK</statusString></ResponseStatus>`)

		default:
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	t.Cleanup(srv.Close)

	u, err := url.Parse(srv.URL)
	if err != nil {
		t.Fatalf("parse server url: %v", err)
	}
	port, _ := strconv.Atoi(u.Port())

	dev := model.Device{
		ID:       1,
		Name:     "Test DVR",
		Host:     u.Hostname(),
		HTTPPort: port,
		RTSPPort: 554,
		Username: expectedUser,
		Password: expectedPass,
	}
	return srv, dev
}

func TestISAPIClientOperations(t *testing.T) {
	_, dev := newMockHikServer(t, "admin", "pass123")
	client := NewClient(dev)
	ctx := context.Background()

	info, err := client.GetDeviceInfo(ctx)
	if err != nil {
		t.Fatalf("GetDeviceInfo() error = %v", err)
	}
	if info.Model != "DS-7216HUHI-K2" || info.DeviceName != "DVR-Office" {
		t.Fatalf("unexpected device info: %+v", info)
	}

	channels, err := client.ListChannels(ctx)
	if err != nil {
		t.Fatalf("ListChannels() error = %v", err)
	}
	if len(channels) != 3 {
		t.Fatalf("expected 3 channels (2 analog + 1 IP), got %d: %+v", len(channels), channels)
	}
	if channels[0].MainStreamID != 101 || channels[1].Enabled != false || channels[2].ChannelNo != 17 {
		t.Fatalf("unexpected channel mapping: %+v", channels)
	}

	start := time.Date(2026, 12, 14, 8, 0, 0, 0, time.UTC)
	end := time.Date(2026, 12, 14, 10, 0, 0, 0, time.UTC)
	segs, err := client.SearchRecordings(ctx, 1, start, end)
	if err != nil {
		t.Fatalf("SearchRecordings() error = %v", err)
	}
	if len(segs) != 2 {
		t.Fatalf("expected 2 paginated segments, got %d", len(segs))
	}

	if err := client.ControlPTZ(ctx, 1, 150, 0, 0); err != nil {
		t.Fatalf("ControlPTZ() error = %v", err)
	}
}

func TestISAPIUnauthorized(t *testing.T) {
	_, dev := newMockHikServer(t, "admin", "correct")
	dev.Password = "wrong"
	client := NewClient(dev)

	_, err := client.GetDeviceInfo(context.Background())
	if !errors.Is(err, ErrUnauthorized) {
		t.Fatalf("expected ErrUnauthorized, got %v", err)
	}
}

func TestSearchRecordingsPartialOnPageError(t *testing.T) {
	calls := 0
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls++
		w.Header().Set("Content-Type", "application/xml")
		if calls == 1 {
			_, _ = io.WriteString(w, `<CMSearchResult>
  <responseStatusStrg>MORE</responseStatusStrg>
  <numOfMatches>2</numOfMatches>
  <matchList>
    <searchMatchItem>
      <trackID>501</trackID>
      <timeSpan><startTime>2026-12-14T08:00:00Z</startTime><endTime>2026-12-14T08:10:00Z</endTime></timeSpan>
      <mediaSegmentDescriptor><contentType>video</contentType><playbackURI>rtsp://192.168.1.10/Streaming/tracks/501</playbackURI></mediaSegmentDescriptor>
    </searchMatchItem>
  </matchList>
</CMSearchResult>`)
			return
		}
		w.WriteHeader(http.StatusInternalServerError)
		_, _ = io.WriteString(w, `<ResponseStatus><statusCode>3</statusCode><subStatusCode>deviceError</subStatusCode></ResponseStatus>`)
	}))
	defer srv.Close()

	u, _ := url.Parse(srv.URL)
	port, _ := strconv.Atoi(u.Port())
	client := NewClient(model.Device{
		Host: u.Hostname(), HTTPPort: port, Username: "admin", Password: "pw",
	})

	start := time.Date(2026, 12, 14, 0, 0, 0, 0, time.UTC)
	end := time.Date(2026, 12, 14, 23, 59, 59, 0, time.UTC)
	segs, err := client.SearchRecordings(context.Background(), 5, start, end)
	if err != nil {
		t.Fatalf("expected partial segments instead of error, got %v", err)
	}
	if len(segs) != 1 || segs[0].TrackID != 501 {
		t.Fatalf("unexpected segments: %+v", segs)
	}
}

func TestSearchRecordingsDeviceErrorReturnsEmpty(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "application/xml")
		w.WriteHeader(http.StatusInternalServerError)
		_, _ = io.WriteString(w, `<ResponseStatus><statusCode>3</statusCode><subStatusCode>deviceError</subStatusCode></ResponseStatus>`)
	}))
	defer srv.Close()

	u, _ := url.Parse(srv.URL)
	port, _ := strconv.Atoi(u.Port())
	client := NewClient(model.Device{
		Host: u.Hostname(), HTTPPort: port, Username: "admin", Password: "pw",
	})

	start := time.Date(2026, 12, 14, 0, 0, 0, 0, time.UTC)
	end := time.Date(2026, 12, 14, 23, 59, 59, 0, time.UTC)
	segs, err := client.SearchRecordings(context.Background(), 5, start, end)
	if err != nil {
		t.Fatalf("expected empty slice on deviceError, got err=%v", err)
	}
	if len(segs) != 0 {
		t.Fatalf("expected 0 segments, got %d", len(segs))
	}
}

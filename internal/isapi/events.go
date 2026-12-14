package isapi

import (
	"bytes"
	"context"
	"crypto/tls"
	"encoding/xml"
	"errors"
	"fmt"
	"io"
	"mime"
	"mime/multipart"
	"net"
	"net/http"
	"strings"
	"time"
)

// AlertEvent represents a parsed Hikvision EventNotificationAlert.
type AlertEvent struct {
	DeviceID         int64  `json:"device_id"`
	DeviceName       string `json:"device_name"`
	ChannelID        int    `json:"channel_id"`
	EventType        string `json:"event_type"`
	EventState       string `json:"event_state"`
	EventDescription string `json:"event_description,omitempty"`
	DateTime         string `json:"date_time"`
	ActivePostCount  int    `json:"active_post_count,omitempty"`
}

type eventNotificationAlertXML struct {
	ChannelID        int    `xml:"channelID"`
	DynChannelID     int    `xml:"dynChannelID"`
	EventType        string `xml:"eventType"`
	EventState       string `xml:"eventState"`
	EventDescription string `xml:"eventDescription"`
	DateTime         string `xml:"dateTime"`
	ActivePostCount  int    `xml:"activePostCount"`
}

// StreamAlerts subscribes to /ISAPI/Event/notification/alertStream and invokes onEvent for each alert.
func (c *Client) StreamAlerts(ctx context.Context, onEvent func(AlertEvent)) error {
	streamClient := &http.Client{
		Transport: &http.Transport{
			DialContext: (&net.Dialer{
				Timeout: 10 * time.Second,
			}).DialContext,
			ResponseHeaderTimeout: 15 * time.Second,
			TLSClientConfig:       &tls.Config{InsecureSkipVerify: true},
		},
	}

	origClient := c.httpClient
	c.httpClient = streamClient
	defer func() { c.httpClient = origClient }()

	resp, err := c.doRequest(ctx, http.MethodGet, "/ISAPI/Event/notification/alertStream", nil, "")
	if err != nil {
		return err
	}
	defer resp.Body.Close()

	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		raw, _ := io.ReadAll(io.LimitReader(resp.Body, 4096))
		return fmt.Errorf("alertStream returned status %d: %s", resp.StatusCode, strings.TrimSpace(string(raw)))
	}

	_, params, err := mime.ParseMediaType(resp.Header.Get("Content-Type"))
	if err == nil && params["boundary"] != "" {
		return c.readMultipartAlerts(ctx, resp.Body, params["boundary"], onEvent)
	}
	return c.readRawXMLAlerts(ctx, resp.Body, onEvent)
}

func (c *Client) readMultipartAlerts(ctx context.Context, r io.Reader, boundary string, onEvent func(AlertEvent)) error {
	boundary = strings.TrimPrefix(boundary, "--")
	mr := multipart.NewReader(r, boundary)
	for {
		if ctx.Err() != nil {
			return ctx.Err()
		}
		part, err := mr.NextPart()
		if errors.Is(err, io.EOF) {
			return nil
		}
		if err != nil {
			return fmt.Errorf("read alert part: %w", err)
		}
		raw, err := io.ReadAll(io.LimitReader(part, 256*1024))
		_ = part.Close()
		if err != nil {
			return fmt.Errorf("read alert body: %w", err)
		}
		if ev, ok := c.parseAlertXML(raw); ok {
			onEvent(ev)
		}
	}
}

func (c *Client) readRawXMLAlerts(ctx context.Context, r io.Reader, onEvent func(AlertEvent)) error {
	buf := make([]byte, 0, 16*1024)
	tmp := make([]byte, 4096)
	const openTag = "<EventNotificationAlert"
	const closeTag = "</EventNotificationAlert>"

	for {
		if ctx.Err() != nil {
			return ctx.Err()
		}
		n, err := r.Read(tmp)
		if n > 0 {
			buf = append(buf, tmp[:n]...)
			for {
				start := bytes.Index(buf, []byte(openTag))
				if start < 0 {
					if len(buf) > len(openTag) {
						buf = buf[len(buf)-len(openTag):]
					}
					break
				}
				end := bytes.Index(buf[start:], []byte(closeTag))
				if end < 0 {
					if start > 0 {
						buf = buf[start:]
					}
					break
				}
				endIdx := start + end + len(closeTag)
				if ev, ok := c.parseAlertXML(buf[start:endIdx]); ok {
					onEvent(ev)
				}
				buf = buf[endIdx:]
			}
		}
		if errors.Is(err, io.EOF) {
			return nil
		}
		if err != nil {
			return err
		}
	}
}

func (c *Client) parseAlertXML(raw []byte) (AlertEvent, bool) {
	var parsed eventNotificationAlertXML
	if err := xml.Unmarshal(raw, &parsed); err != nil {
		return AlertEvent{}, false
	}
	if parsed.EventType == "" && parsed.EventState == "" {
		return AlertEvent{}, false
	}
	chID := parsed.ChannelID
	if chID == 0 {
		chID = parsed.DynChannelID
	}
	return AlertEvent{
		DeviceID:         c.device.ID,
		DeviceName:       c.device.Name,
		ChannelID:        chID,
		EventType:        parsed.EventType,
		EventState:       parsed.EventState,
		EventDescription: parsed.EventDescription,
		DateTime:         parsed.DateTime,
		ActivePostCount:  parsed.ActivePostCount,
	}, true
}

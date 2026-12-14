package isapi

import (
	"context"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strconv"
	"testing"

	"github.com/andysu/hik-client/internal/model"
)

func TestStreamAlertsMultipart(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/ISAPI/Event/notification/alertStream" {
			w.WriteHeader(http.StatusNotFound)
			return
		}
		w.Header().Set("Content-Type", "multipart/mixed; boundary=boundary")
		w.WriteHeader(http.StatusOK)
		_, _ = io.WriteString(w, "--boundary\r\nContent-Type: application/xml\r\n\r\n"+
			`<EventNotificationAlert version="2.0" xmlns="http://www.hikvision.com/ver20/XMLSchema">
  <channelID>1</channelID>
  <dateTime>2026-12-14T15:00:00Z</dateTime>
  <activePostCount>1</activePostCount>
  <eventType>VMD</eventType>
  <eventState>active</eventState>
  <eventDescription>Motion alarm</eventDescription>
</EventNotificationAlert>`+
			"\r\n--boundary\r\nContent-Type: application/xml\r\n\r\n"+
			`<EventNotificationAlert version="2.0" xmlns="http://www.hikvision.com/ver20/XMLSchema">
  <dynChannelID>4</dynChannelID>
  <dateTime>2026-12-14T15:00:05Z</dateTime>
  <eventType>linedetection</eventType>
  <eventState>inactive</eventState>
</EventNotificationAlert>`+
			"\r\n--boundary--\r\n")
	}))
	defer srv.Close()

	u, _ := url.Parse(srv.URL)
	port, _ := strconv.Atoi(u.Port())

	client := NewClient(model.Device{
		ID:       7,
		Name:     "DVR-1",
		Host:     u.Hostname(),
		HTTPPort: port,
		Username: "admin",
		Password: "pw",
	})

	var got []AlertEvent
	err := client.StreamAlerts(context.Background(), func(ev AlertEvent) {
		got = append(got, ev)
	})
	if err != nil {
		t.Fatalf("StreamAlerts() error = %v", err)
	}
	if len(got) != 2 {
		t.Fatalf("expected 2 events, got %d", len(got))
	}
	if got[0].DeviceID != 7 || got[0].ChannelID != 1 || got[0].EventType != "VMD" || got[0].EventState != "active" {
		t.Fatalf("unexpected first alert: %+v", fmt.Sprintf("%+v", got[0]))
	}
	if got[1].ChannelID != 4 || got[1].EventType != "linedetection" {
		t.Fatalf("unexpected second alert: %+v", got[1])
	}
}

package media

import (
	"testing"
	"time"

	"github.com/andysu/hik-client/internal/model"
)

func TestBuildLiveRTSPURL(t *testing.T) {
	dev := model.Device{
		Host:     "192.168.1.50",
		RTSPPort: 554,
		Username: "admin",
		Password: "p@ss:word",
	}

	mainURL, err := BuildLiveRTSPURL(dev, 3, "main")
	if err != nil {
		t.Fatalf("BuildLiveRTSPURL(main) error = %v", err)
	}
	wantMain := "rtsp://admin:p%40ss%3Aword@192.168.1.50:554/Streaming/Channels/301"
	if mainURL != wantMain {
		t.Fatalf("got %q, want %q", mainURL, wantMain)
	}

	subURL, err := BuildLiveRTSPURL(dev, 3, "sub")
	if err != nil {
		t.Fatalf("BuildLiveRTSPURL(sub) error = %v", err)
	}
	wantSub := "rtsp://admin:p%40ss%3Aword@192.168.1.50:554/Streaming/Channels/302"
	if subURL != wantSub {
		t.Fatalf("got %q, want %q", subURL, wantSub)
	}
}

func TestBuildPlaybackRTSPURL(t *testing.T) {
	dev := model.Device{
		Host:     "10.0.0.10",
		RTSPPort: 1554,
		Username: "viewer",
		Password: "123",
	}
	start := time.Date(2026, 12, 14, 8, 15, 0, 0, time.UTC)
	end := time.Date(2026, 12, 14, 9, 0, 0, 0, time.UTC)

	got, err := BuildPlaybackRTSPURL(dev, 2, start, end)
	if err != nil {
		t.Fatalf("BuildPlaybackRTSPURL() error = %v", err)
	}
	want := "rtsp://viewer:123@10.0.0.10:1554/Streaming/tracks/201?endtime=20261214t090000z&starttime=20261214t081500z"
	if got != want {
		t.Fatalf("got %q, want %q", got, want)
	}

	if _, err := BuildPlaybackRTSPURL(dev, 2, end, start); err == nil {
		t.Fatalf("expected error when end <= start")
	}
}

func TestInjectCredentials(t *testing.T) {
	dev := model.Device{
		Host:     "192.168.1.64",
		RTSPPort: 554,
		Username: "admin",
		Password: "secret",
	}
	raw := "rtsp://192.168.1.64/Streaming/tracks/101?starttime=20261214T080000Z&endtime=20261214T090000Z"
	got, err := InjectCredentials(raw, dev)
	if err != nil {
		t.Fatalf("InjectCredentials() error = %v", err)
	}
	want := "rtsp://admin:secret@192.168.1.64:554/Streaming/tracks/101?starttime=20261214T080000Z&endtime=20261214T090000Z"
	if got != want {
		t.Fatalf("got %q, want %q", got, want)
	}
}

package media

import (
	"context"
	"testing"
)

func TestManagerLifecycleAndValidation(t *testing.T) {
	mgr, err := NewManager()
	if err != nil {
		t.Fatalf("NewManager() error = %v", err)
	}
	defer mgr.Close()

	if mgr.ActiveCount() != 0 {
		t.Fatalf("expected 0 active sessions, got %d", mgr.ActiveCount())
	}

	if _, err := mgr.ExchangeWebRTC(context.Background(), "k", "rtsp://127.0.0.1:1/x", ""); err == nil {
		t.Fatalf("expected error for empty SDP offer")
	}

	if got := sanitizeFilename("clip\"\r\n.mp4"); got != "clip.mp4" {
		t.Fatalf("unexpected sanitized filename: %q", got)
	}
	if got := sanitizeFilename(""); got != "export.mp4" {
		t.Fatalf("unexpected default filename: %q", got)
	}
}

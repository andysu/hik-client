package media

import (
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/gorilla/websocket"
)

func TestIncompatibleTracksAndHEVCDetection(t *testing.T) {
	err := &IncompatibleTracksError{SourceCodecs: []string{"H265"}, HasAudio: false}
	if !err.HasH265() {
		t.Fatalf("expected HasH265() to be true")
	}
	if !strings.Contains(err.Error(), "H265") {
		t.Fatalf("unexpected error string: %q", err.Error())
	}

	h264Only := &IncompatibleTracksError{SourceCodecs: []string{"H264"}}
	if h264Only.HasH265() {
		t.Fatalf("expected HasH265() to be false for H264")
	}

	if clientSupportsHEVC("avc1.640029,mp4a.40.2") {
		t.Fatalf("expected false for H264-only client codecs")
	}
	if !clientSupportsHEVC("avc1.640029,hvc1.1.6.L153.B0") {
		t.Fatalf("expected true for hvc1 client codecs")
	}
	if !clientSupportsHEVC("hev1.1.6.L93.B0") {
		t.Fatalf("expected true for hev1 client codecs")
	}
}

func TestBuildFFmpegTranscodeArgs(t *testing.T) {
	noAudio := buildFFmpegTranscodeArgs("rtsp://example/101", false)
	if !slices.Contains(noAudio, "-an") {
		t.Fatalf("expected -an flag when hasAudio=false: %v", noAudio)
	}
	if !slices.Contains(noAudio, "libx264") || !slices.Contains(noAudio, "frag_keyframe+empty_moov+default_base_moof") {
		t.Fatalf("missing expected transcode flags: %v", noAudio)
	}

	withAudio := buildFFmpegTranscodeArgs("rtsp://example/101", true)
	if slices.Contains(withAudio, "-an") || !slices.Contains(withAudio, "aac") {
		t.Fatalf("expected aac audio flags when hasAudio=true: %v", withAudio)
	}
}

func TestStreamFFmpegMSEWithMockExecutable(t *testing.T) {
	// Create a tiny executable script acting as ffmpeg outputting fMP4 bytes.
	scriptPath := filepath.Join(t.TempDir(), "mock-ffmpeg.sh")
	if err := os.WriteFile(scriptPath, []byte("#!/bin/sh\nprintf 'ftypmoofmdat'\n"), 0o755); err != nil {
		t.Fatalf("write mock ffmpeg: %v", err)
	}

	upgrader := websocket.Upgrader{CheckOrigin: func(_ *http.Request) bool { return true }}
	done := make(chan error, 1)

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		conn, err := upgrader.Upgrade(w, r, nil)
		if err != nil {
			done <- err
			return
		}
		defer conn.Close()
		done <- streamFFmpegMSE(r.Context(), scriptPath, "rtsp://example/101", false, conn)
	}))
	defer srv.Close()

	wsURL := "ws" + strings.TrimPrefix(srv.URL, "http")
	clientConn, _, err := websocket.DefaultDialer.Dial(wsURL, nil)
	if err != nil {
		t.Fatalf("ws dial: %v", err)
	}
	defer clientConn.Close()

	mt, msg, err := clientConn.ReadMessage()
	if err != nil || mt != websocket.TextMessage || !strings.Contains(string(msg), "avc1.42E01F") {
		t.Fatalf("unexpected first WS message: mt=%d msg=%q err=%v", mt, string(msg), err)
	}

	mt, binMsg, err := clientConn.ReadMessage()
	if err != nil || mt != websocket.BinaryMessage || string(binMsg) != "ftypmoofmdat" {
		t.Fatalf("unexpected binary WS message: mt=%d msg=%q err=%v", mt, string(binMsg), err)
	}

	if err := <-done; err != nil {
		t.Fatalf("streamFFmpegMSE() error = %v", err)
	}
}

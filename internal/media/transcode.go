package media

import (
	"context"
	"errors"
	"fmt"
	"io"
	"os/exec"
	"strings"
	"time"

	"github.com/gorilla/websocket"
)

// IncompatibleTracksError indicates the RTSP source codecs do not match the consumer.
type IncompatibleTracksError struct {
	SourceCodecs []string
	HasAudio     bool
}

func (e *IncompatibleTracksError) Error() string {
	return fmt.Sprintf("no compatible media tracks (source codecs: %v)", e.SourceCodecs)
}

func (e *IncompatibleTracksError) HasH265() bool {
	for _, c := range e.SourceCodecs {
		if strings.EqualFold(c, "H265") || strings.EqualFold(c, "HEVC") {
			return true
		}
	}
	return false
}

func clientSupportsHEVC(codecs string) bool {
	lower := strings.ToLower(codecs)
	return strings.Contains(lower, "hvc1") || strings.Contains(lower, "hev1")
}

func buildFFmpegTranscodeArgs(rtspURL string, hasAudio bool) []string {
	args := []string{
		"-hide_banner",
		"-loglevel", "error",
		"-rtsp_transport", "tcp",
		"-i", rtspURL,
		"-c:v", "libx264",
		"-preset", "ultrafast",
		"-tune", "zerolatency",
		"-profile:v", "baseline",
		"-level", "3.1",
		"-pix_fmt", "yuv420p",
	}
	if hasAudio {
		args = append(args, "-c:a", "aac", "-ac", "1", "-ar", "16000")
	} else {
		args = append(args, "-an")
	}
	args = append(args,
		"-movflags", "frag_keyframe+empty_moov+default_base_moof",
		"-f", "mp4",
		"pipe:1",
	)
	return args
}

func streamFFmpegMSE(ctx context.Context, ffmpegPath, rtspURL string, hasAudio bool, wsConn *websocket.Conn) error {
	cmdCtx, cancel := context.WithCancel(ctx)
	defer cancel()

	cmd := exec.CommandContext(cmdCtx, ffmpegPath, buildFFmpegTranscodeArgs(rtspURL, hasAudio)...)
	cmd.WaitDelay = 2 * time.Second

	stdout, err := cmd.StdoutPipe()
	if err != nil {
		return fmt.Errorf("ffmpeg stdout pipe: %w", err)
	}
	if err := cmd.Start(); err != nil {
		return fmt.Errorf("start ffmpeg: %w", err)
	}
	defer func() {
		cancel()
		if cmd.Process != nil {
			_ = cmd.Process.Kill()
		}
		_ = cmd.Wait()
	}()

	mimeType := `video/mp4; codecs="avc1.42E01F"`
	if hasAudio {
		mimeType = `video/mp4; codecs="avc1.42E01F, mp4a.40.2"`
	}

	writer := &wsBinaryWriter{conn: wsConn}
	if err := writer.WriteJSON(map[string]any{
		"type":  "mse",
		"value": mimeType,
	}); err != nil {
		return err
	}

	// Detect WebSocket client disconnect immediately.
	go func() {
		defer cancel()
		for {
			if _, _, err := wsConn.ReadMessage(); err != nil {
				return
			}
		}
	}()

	buf := make([]byte, 32*1024)
	for {
		n, readErr := stdout.Read(buf)
		if n > 0 {
			if _, wErr := writer.Write(buf[:n]); wErr != nil {
				return wErr
			}
		}
		if errors.Is(readErr, io.EOF) {
			return nil
		}
		if readErr != nil {
			if cmdCtx.Err() != nil {
				return nil
			}
			return readErr
		}
	}
}

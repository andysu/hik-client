package media

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os/exec"
	"strings"
	"sync"
	"time"

	"github.com/AlexxIT/go2rtc/pkg/core"
	"github.com/AlexxIT/go2rtc/pkg/mp4"
	"github.com/AlexxIT/go2rtc/pkg/rtsp"
	gortc "github.com/AlexxIT/go2rtc/pkg/webrtc"
	"github.com/gorilla/websocket"
	pion "github.com/pion/webrtc/v4"
)

// StreamSession shares a single RTSP producer across multiple consumers.
type StreamSession struct {
	key     string
	rtspURL string

	mu        sync.Mutex
	conn      *rtsp.Conn
	receivers map[*core.Codec]*core.Receiver
	consumers map[core.Consumer]struct{}
	started   bool
	closed    bool
	onEmpty   func()
}

// Manager coordinates active RTSP stream sessions and WebRTC API configuration.
type Manager struct {
	mu       sync.Mutex
	sessions map[string]*StreamSession
	webrtc   *pion.API
	iceCfg   pion.Configuration
	lookPath func(string) (string, error)
}

// NewManager initializes a media Manager backed by go2rtc packages.
func NewManager() (*Manager, error) {
	api, err := gortc.NewServerAPI("", "", nil)
	if err != nil {
		return nil, fmt.Errorf("init webrtc api: %w", err)
	}
	return &Manager{
		sessions: make(map[string]*StreamSession),
		webrtc:   api,
		iceCfg: pion.Configuration{
			ICEServers: []pion.ICEServer{
				{URLs: []string{"stun:stun.cloudflare.com:3478"}},
			},
			SDPSemantics: pion.SDPSemanticsUnifiedPlanWithFallback,
		},
		lookPath: exec.LookPath,
	}, nil
}

// Close terminates all active stream sessions.
func (m *Manager) Close() {
	m.mu.Lock()
	sessions := make([]*StreamSession, 0, len(m.sessions))
	for _, s := range m.sessions {
		sessions = append(sessions, s)
	}
	m.sessions = make(map[string]*StreamSession)
	m.mu.Unlock()

	for _, s := range sessions {
		s.forceClose()
	}
}

func (s *StreamSession) isClosed() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.closed
}

func (m *Manager) getOrCreateSession(key, rtspURL string) *StreamSession {
	m.mu.Lock()
	defer m.mu.Unlock()

	if s, ok := m.sessions[key]; ok && !s.isClosed() {
		return s
	}
	s := &StreamSession{
		key:       key,
		rtspURL:   rtspURL,
		receivers: make(map[*core.Codec]*core.Receiver),
		consumers: make(map[core.Consumer]struct{}),
	}
	s.onEmpty = func() {
		m.mu.Lock()
		if cur, ok := m.sessions[key]; ok && cur == s {
			delete(m.sessions, key)
		}
		m.mu.Unlock()
	}
	m.sessions[key] = s
	return s
}

func (s *StreamSession) ensureDialed() error {
	s.mu.Lock()
	defer s.mu.Unlock()

	if s.closed {
		return errors.New("stream session closed")
	}
	if s.conn != nil {
		return nil
	}

	conn := rtsp.NewClient(s.rtspURL)
	conn.Backchannel = false
	conn.Transport = "tcp"
	conn.Timeout = 10
	if err := conn.Dial(); err != nil {
		_ = conn.Close()
		return fmt.Errorf("rtsp dial: %w", err)
	}
	if err := conn.Describe(); err != nil {
		_ = conn.Close()
		return fmt.Errorf("rtsp describe: %w", err)
	}
	s.conn = conn
	return nil
}

func (s *StreamSession) attachConsumer(cons core.Consumer) error {
	if err := s.ensureDialed(); err != nil {
		return err
	}

	s.mu.Lock()
	defer s.mu.Unlock()

	if s.conn == nil {
		return errors.New("rtsp connection unavailable")
	}

	matched := 0
	for _, consMedia := range cons.GetMedias() {
		for _, prodMedia := range s.conn.GetMedias() {
			if prodMedia.Direction != core.DirectionRecvonly {
				continue
			}
			prodCodec, consCodec := prodMedia.MatchMedia(consMedia)
			if prodCodec == nil {
				continue
			}
			rx, ok := s.receivers[prodCodec]
			if !ok {
				var err error
				rx, err = s.conn.GetTrack(prodMedia, prodCodec)
				if err != nil {
					continue
				}
				s.receivers[prodCodec] = rx
			}
			if err := cons.AddTrack(consMedia, consCodec, rx); err != nil {
				continue
			}
			matched++
			if !consMedia.MatchAll() {
				break
			}
		}
	}

	if matched == 0 {
		var srcCodecs []string
		hasAudio := false
		for _, pm := range s.conn.GetMedias() {
			if pm.Direction == core.DirectionRecvonly {
				if pm.Kind == core.KindAudio {
					hasAudio = true
				}
				for _, c := range pm.Codecs {
					srcCodecs = append(srcCodecs, c.Name)
				}
			}
		}
		return &IncompatibleTracksError{
			SourceCodecs: srcCodecs,
			HasAudio:     hasAudio,
		}
	}

	s.consumers[cons] = struct{}{}
	if !s.started {
		s.started = true
		go func(c *rtsp.Conn) {
			_ = c.Start()
			s.forceClose()
		}(s.conn)
	}
	return nil
}

func (s *StreamSession) detachConsumer(cons core.Consumer) {
	_ = cons.Stop()

	s.mu.Lock()
	delete(s.consumers, cons)
	empty := len(s.consumers) == 0
	conn := s.conn
	if empty {
		s.closed = true
		s.conn = nil
	}
	s.mu.Unlock()

	if empty {
		if conn != nil {
			_ = conn.Close()
		}
		if s.onEmpty != nil {
			s.onEmpty()
		}
	}
}

func (s *StreamSession) forceClose() {
	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		return
	}
	s.closed = true
	conn := s.conn
	s.conn = nil
	consumers := make([]core.Consumer, 0, len(s.consumers))
	for c := range s.consumers {
		consumers = append(consumers, c)
	}
	s.consumers = make(map[core.Consumer]struct{})
	s.mu.Unlock()

	for _, c := range consumers {
		_ = c.Stop()
	}
	if conn != nil {
		_ = conn.Close()
	}
	if s.onEmpty != nil {
		s.onEmpty()
	}
}

// ActiveCount returns the number of active stream sessions (useful for diagnostics/tests).
func (m *Manager) ActiveCount() int {
	m.mu.Lock()
	defer m.mu.Unlock()
	return len(m.sessions)
}

// ExchangeWebRTC negotiates a WebRTC SDP answer for an RTSP stream.
func (m *Manager) ExchangeWebRTC(ctx context.Context, streamKey, rtspURL, offerSDP string) (string, error) {
	if strings.TrimSpace(offerSDP) == "" {
		return "", errors.New("empty SDP offer")
	}

	pc, err := m.webrtc.NewPeerConnection(m.iceCfg)
	if err != nil {
		return "", fmt.Errorf("create peer connection: %w", err)
	}

	conn := gortc.NewConn(pc)
	conn.Mode = core.ModePassiveConsumer
	conn.Protocol = "http"

	if err := conn.SetOffer(offerSDP); err != nil {
		_ = conn.Close()
		return "", fmt.Errorf("set offer: %w", err)
	}

	sess := m.getOrCreateSession(streamKey, rtspURL)
	if err := sess.attachConsumer(conn); err != nil {
		_ = conn.Close()
		sess.detachConsumer(conn)
		return "", err
	}

	conn.Listen(func(msg any) {
		if state, ok := msg.(pion.PeerConnectionState); ok {
			if state == pion.PeerConnectionStateClosed || state == pion.PeerConnectionStateFailed {
				sess.detachConsumer(conn)
			}
		}
	})

	answer, err := conn.GetCompleteAnswer(nil, nil)
	if err != nil {
		sess.detachConsumer(conn)
		return "", fmt.Errorf("get answer: %w", err)
	}

	select {
	case <-ctx.Done():
		sess.detachConsumer(conn)
		return "", ctx.Err()
	default:
		return answer, nil
	}
}

type wsBinaryWriter struct {
	conn *websocket.Conn
	mu   sync.Mutex
}

func (w *wsBinaryWriter) Write(p []byte) (int, error) {
	w.mu.Lock()
	defer w.mu.Unlock()
	_ = w.conn.SetWriteDeadline(time.Now().Add(10 * time.Second))
	if err := w.conn.WriteMessage(websocket.BinaryMessage, p); err != nil {
		return 0, err
	}
	return len(p), nil
}

func (w *wsBinaryWriter) WriteJSON(v any) error {
	w.mu.Lock()
	defer w.mu.Unlock()
	_ = w.conn.SetWriteDeadline(time.Now().Add(10 * time.Second))
	return w.conn.WriteJSON(v)
}

// StreamMSE streams fragmented MP4 over WebSocket using go2rtc's MSE JSON+binary framing.
func (m *Manager) StreamMSE(ctx context.Context, streamKey, rtspURL, codecs string, wsConn *websocket.Conn) error {
	var medias []*core.Media
	if strings.TrimSpace(codecs) != "" {
		medias = mp4.ParseCodecs(codecs, true)
	}

	cons := mp4.NewConsumer(medias)
	cons.FormatName = "mse/fmp4"
	cons.Protocol = "ws"

	sess := m.getOrCreateSession(streamKey, rtspURL)
	if err := sess.attachConsumer(cons); err != nil {
		var incompat *IncompatibleTracksError
		if errors.As(err, &incompat) && incompat.HasH265() && !clientSupportsHEVC(codecs) {
			sess.detachConsumer(cons)
			ffmpegPath, lpErr := m.lookPath("ffmpeg")
			if lpErr != nil {
				return fmt.Errorf("source stream uses H.265/HEVC which this browser does not support in MSE; install ffmpeg on the server for automatic H.264 transcoding (source codecs: %v)", incompat.SourceCodecs)
			}
			return streamFFmpegMSE(ctx, ffmpegPath, rtspURL, incompat.HasAudio, wsConn)
		}
		return err
	}
	defer sess.detachConsumer(cons)

	writer := &wsBinaryWriter{conn: wsConn}
	if err := writer.WriteJSON(map[string]any{
		"type":  "mse",
		"value": mp4.ContentType(cons.Codecs()),
	}); err != nil {
		return err
	}

	ctx, cancel := context.WithCancel(ctx)
	defer cancel()

	// Drain client messages so disconnects are detected immediately.
	go func() {
		defer cancel()
		for {
			if _, _, err := wsConn.ReadMessage(); err != nil {
				return
			}
		}
	}()

	go func() {
		<-ctx.Done()
		_ = cons.Stop()
	}()

	_, err := cons.WriteTo(writer)
	if err != nil && !errors.Is(err, io.EOF) {
		return err
	}
	return nil
}

// StreamMP4 writes fragmented MP4 over HTTP (for live viewing or timed archive export).
func (m *Manager) StreamMP4(ctx context.Context, w http.ResponseWriter, streamKey, rtspURL, filename string, maxDuration time.Duration) error {
	cons := mp4.NewConsumer(nil)
	cons.FormatName = "mp4"
	cons.Protocol = "http"

	sess := m.getOrCreateSession(streamKey, rtspURL)
	if err := sess.attachConsumer(cons); err != nil {
		return err
	}
	defer sess.detachConsumer(cons)

	if maxDuration > 0 {
		var cancel context.CancelFunc
		ctx, cancel = context.WithTimeout(ctx, maxDuration)
		defer cancel()
	}

	go func() {
		<-ctx.Done()
		_ = cons.Stop()
	}()

	header := w.Header()
	header.Set("Content-Type", mp4.ContentType(cons.Codecs()))
	if filename != "" {
		header.Set("Content-Disposition", fmt.Sprintf(`attachment; filename="%s"`, sanitizeFilename(filename)))
	}

	_, err := cons.WriteTo(w)
	if err != nil && !errors.Is(err, io.EOF) && ctx.Err() == nil {
		return err
	}
	return nil
}

func sanitizeFilename(name string) string {
	name = strings.ReplaceAll(name, `"`, "")
	name = strings.ReplaceAll(name, "\r", "")
	name = strings.ReplaceAll(name, "\n", "")
	if name == "" {
		return "export.mp4"
	}
	return name
}

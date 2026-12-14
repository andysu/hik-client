package api

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"log"
	"net"
	"net/http"
	"os"
	"path"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/andysu/hik-client/internal/hikconnect"
	"github.com/andysu/hik-client/internal/isapi"
	"github.com/andysu/hik-client/internal/media"
	"github.com/andysu/hik-client/internal/model"
	"github.com/andysu/hik-client/internal/store"
	"github.com/gorilla/websocket"
)

// ISAPIClient defines device operations needed by the HTTP API.
type ISAPIClient interface {
	GetDeviceInfo(ctx context.Context) (isapi.DeviceInfo, error)
	ListChannels(ctx context.Context) ([]model.Channel, error)
	SearchRecordings(ctx context.Context, channelNo int, start, end time.Time) ([]isapi.RecordingSegment, error)
	DownloadRecording(ctx context.Context, playbackURI string) (io.ReadCloser, string, error)
	ControlPTZ(ctx context.Context, channelNo int, pan, tilt, zoom int) error
	StreamAlerts(ctx context.Context, onEvent func(isapi.AlertEvent)) error
}

// MediaStreamer abstracts WebRTC/MSE/MP4 streaming over RTSP.
type MediaStreamer interface {
	ExchangeWebRTC(ctx context.Context, streamKey, rtspURL, offerSDP string) (string, error)
	StreamMSE(ctx context.Context, streamKey, rtspURL, codecs string, wsConn *websocket.Conn) error
	StreamMP4(ctx context.Context, w http.ResponseWriter, streamKey, rtspURL, filename string, maxDuration time.Duration) error
}

// Server exposes REST API endpoints backed by Store.
type Server struct {
	store             *store.Store
	media             MediaStreamer
	mux               *http.ServeMux
	newISAPIClient    func(model.Device) ISAPIClient
	newCloudProvider  func(baseURL string) hikconnect.Provider
	wsUpgrader        websocket.Upgrader
}

// NewServer creates a configured HTTP handler for the backend API.
func NewServer(s *store.Store, m MediaStreamer) *Server {
	srv := &Server{
		store: s,
		media: m,
		mux:   http.NewServeMux(),
		newISAPIClient: func(d model.Device) ISAPIClient {
			return isapi.NewClient(d)
		},
		newCloudProvider: func(baseURL string) hikconnect.Provider {
			return hikconnect.NewClient(baseURL)
		},
		wsUpgrader: websocket.Upgrader{
			ReadBufferSize:  4096,
			WriteBufferSize: 512 * 1024,
			CheckOrigin: func(_ *http.Request) bool {
				return true
			},
		},
	}
	srv.routes()
	return srv
}

// Handler returns the root HTTP handler wrapped with request logging.
func (s *Server) Handler() http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if !strings.HasPrefix(r.URL.Path, "/api/") {
			s.mux.ServeHTTP(w, r)
			return
		}
		start := time.Now()
		lrw := &loggingResponseWriter{ResponseWriter: w, status: http.StatusOK}
		s.mux.ServeHTTP(lrw, r)
		log.Printf("[http] %s %s -> %d (%s)", r.Method, r.URL.RequestURI(), lrw.status, time.Since(start).Round(time.Millisecond))
	})
}

type loggingResponseWriter struct {
	http.ResponseWriter
	status int
}

func (w *loggingResponseWriter) WriteHeader(code int) {
	w.status = code
	w.ResponseWriter.WriteHeader(code)
}

func (w *loggingResponseWriter) Flush() {
	if f, ok := w.ResponseWriter.(http.Flusher); ok {
		f.Flush()
	}
}

func (w *loggingResponseWriter) Hijack() (net.Conn, *bufio.ReadWriter, error) {
	if h, ok := w.ResponseWriter.(http.Hijacker); ok {
		return h.Hijack()
	}
	return nil, nil, errors.New("hijacker not supported")
}

func (w *loggingResponseWriter) Unwrap() http.ResponseWriter {
	return w.ResponseWriter
}

// MountStatic serves the built Web UI from dir with index.html fallback for non-API routes.
func (s *Server) MountStatic(dir string) {
	if dir == "" {
		return
	}
	s.MountFS(os.DirFS(dir))
}

// MountFS serves the built Web UI from an fs.FS with index.html fallback for non-API routes.
func (s *Server) MountFS(fsys fs.FS) {
	if fsys == nil {
		return
	}
	fileServer := http.FileServer(http.FS(fsys))
	s.mux.HandleFunc("/", func(w http.ResponseWriter, r *http.Request) {
		if strings.HasPrefix(r.URL.Path, "/api/") {
			writeError(w, http.StatusNotFound, "endpoint not found")
			return
		}
		clean := strings.TrimPrefix(path.Clean("/"+r.URL.Path), "/")
		if clean == "" {
			clean = "index.html"
		}
		if info, err := fs.Stat(fsys, clean); err == nil && !info.IsDir() {
			fileServer.ServeHTTP(w, r)
			return
		}
		data, err := fs.ReadFile(fsys, "index.html")
		if err != nil {
			http.NotFound(w, r)
			return
		}
		w.Header().Set("Content-Type", "text/html; charset=utf-8")
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write(data)
	})
}

func (s *Server) routes() {
	s.mux.HandleFunc("GET /api/health", s.handleHealth)
	s.mux.HandleFunc("GET /api/devices", s.handleListDevices)
	s.mux.HandleFunc("POST /api/devices", s.handleCreateDevice)
	s.mux.HandleFunc("GET /api/devices/{id}", s.handleGetDevice)
	s.mux.HandleFunc("PUT /api/devices/{id}", s.handleUpdateDevice)
	s.mux.HandleFunc("DELETE /api/devices/{id}", s.handleDeleteDevice)
	s.mux.HandleFunc("GET /api/devices/{id}/channels", s.handleListChannels)
	s.mux.HandleFunc("GET /api/devices/{id}/info", s.handleDeviceInfo)
	s.mux.HandleFunc("POST /api/devices/{id}/sync", s.handleSyncChannels)
	s.mux.HandleFunc("POST /api/devices/{id}/search", s.handleSearchRecordings)
	s.mux.HandleFunc("GET /api/devices/{id}/download", s.handleDownloadRecording)
	s.mux.HandleFunc("POST /api/devices/{id}/ptz", s.handlePTZ)
	s.mux.HandleFunc("GET /api/alerts/stream", s.handleAlertsStream)
	s.mux.HandleFunc("GET /api/cloud/accounts", s.handleListCloudAccounts)
	s.mux.HandleFunc("POST /api/cloud/hikconnect/login", s.handleHikConnectLogin)
	s.mux.HandleFunc("POST /api/cloud/accounts/{id}/sync", s.handleSyncCloudAccount)
	s.mux.HandleFunc("DELETE /api/cloud/accounts/{id}", s.handleDeleteCloudAccount)
	s.mux.HandleFunc("POST /api/streams/webrtc", s.handleStreamWebRTC)
	s.mux.HandleFunc("GET /api/streams/mse", s.handleStreamMSE)
	s.mux.HandleFunc("GET /api/streams/mp4", s.handleStreamMP4)
}

func (s *Server) handleHealth(w http.ResponseWriter, _ *http.Request) {
	writeJSON(w, http.StatusOK, map[string]string{"status": "ok"})
}

func (s *Server) handleListDevices(w http.ResponseWriter, r *http.Request) {
	devices, err := s.store.ListDevices(r.Context())
	if err != nil {
		writeError(w, http.StatusInternalServerError, "failed to list devices")
		return
	}
	writeJSON(w, http.StatusOK, devices)
}

func (s *Server) handleCreateDevice(w http.ResponseWriter, r *http.Request) {
	var in model.DeviceInput
	if err := decodeJSON(r, &in); err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	if err := in.NormalizeAndValidate(true); err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}

	device, err := s.store.CreateDevice(r.Context(), in)
	if err != nil {
		writeError(w, http.StatusInternalServerError, "failed to create device")
		return
	}
	writeJSON(w, http.StatusCreated, device)
}

func (s *Server) handleGetDevice(w http.ResponseWriter, r *http.Request) {
	id, ok := parseID(w, r)
	if !ok {
		return
	}
	device, err := s.store.GetDevice(r.Context(), id)
	if errors.Is(err, store.ErrNotFound) {
		writeError(w, http.StatusNotFound, "device not found")
		return
	}
	if err != nil {
		writeError(w, http.StatusInternalServerError, "failed to get device")
		return
	}
	writeJSON(w, http.StatusOK, device)
}

func (s *Server) handleUpdateDevice(w http.ResponseWriter, r *http.Request) {
	id, ok := parseID(w, r)
	if !ok {
		return
	}

	var in model.DeviceInput
	if err := decodeJSON(r, &in); err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	if err := in.NormalizeAndValidate(false); err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}

	device, err := s.store.UpdateDevice(r.Context(), id, in)
	if errors.Is(err, store.ErrNotFound) {
		writeError(w, http.StatusNotFound, "device not found")
		return
	}
	if err != nil {
		writeError(w, http.StatusInternalServerError, "failed to update device")
		return
	}
	writeJSON(w, http.StatusOK, device)
}

func (s *Server) handleDeleteDevice(w http.ResponseWriter, r *http.Request) {
	id, ok := parseID(w, r)
	if !ok {
		return
	}
	err := s.store.DeleteDevice(r.Context(), id)
	if errors.Is(err, store.ErrNotFound) {
		writeError(w, http.StatusNotFound, "device not found")
		return
	}
	if err != nil {
		writeError(w, http.StatusInternalServerError, "failed to delete device")
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func (s *Server) handleListChannels(w http.ResponseWriter, r *http.Request) {
	id, ok := parseID(w, r)
	if !ok {
		return
	}
	channels, err := s.store.ListChannels(r.Context(), id)
	if errors.Is(err, store.ErrNotFound) {
		writeError(w, http.StatusNotFound, "device not found")
		return
	}
	if err != nil {
		writeError(w, http.StatusInternalServerError, "failed to list channels")
		return
	}
	writeJSON(w, http.StatusOK, channels)
}

func (s *Server) handleDeviceInfo(w http.ResponseWriter, r *http.Request) {
	id, ok := parseID(w, r)
	if !ok {
		return
	}
	device, err := s.store.GetDevice(r.Context(), id)
	if errors.Is(err, store.ErrNotFound) {
		writeError(w, http.StatusNotFound, "device not found")
		return
	}
	if err != nil {
		writeError(w, http.StatusInternalServerError, "failed to get device")
		return
	}

	info, err := s.newISAPIClient(device).GetDeviceInfo(r.Context())
	if errors.Is(err, isapi.ErrUnauthorized) {
		writeError(w, http.StatusUnauthorized, "device rejected credentials")
		return
	}
	if err != nil {
		writeError(w, http.StatusBadGateway, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, info)
}

func (s *Server) handleSyncChannels(w http.ResponseWriter, r *http.Request) {
	id, ok := parseID(w, r)
	if !ok {
		return
	}
	device, err := s.store.GetDevice(r.Context(), id)
	if errors.Is(err, store.ErrNotFound) {
		writeError(w, http.StatusNotFound, "device not found")
		return
	}
	if err != nil {
		writeError(w, http.StatusInternalServerError, "failed to get device")
		return
	}

	channels, err := s.newISAPIClient(device).ListChannels(r.Context())
	if errors.Is(err, isapi.ErrUnauthorized) {
		writeError(w, http.StatusUnauthorized, "device rejected credentials")
		return
	}
	if err != nil {
		writeError(w, http.StatusBadGateway, err.Error())
		return
	}

	if err := s.store.ReplaceChannels(r.Context(), id, channels); err != nil {
		writeError(w, http.StatusInternalServerError, "failed to save channels")
		return
	}
	saved, err := s.store.ListChannels(r.Context(), id)
	if err != nil {
		writeError(w, http.StatusInternalServerError, "failed to load synced channels")
		return
	}
	writeJSON(w, http.StatusOK, saved)
}

type searchRequest struct {
	ChannelNo int    `json:"channel_no"`
	Start     string `json:"start"`
	End       string `json:"end"`
}

func (s *Server) handleSearchRecordings(w http.ResponseWriter, r *http.Request) {
	id, ok := parseID(w, r)
	if !ok {
		return
	}
	var req searchRequest
	if err := decodeJSON(r, &req); err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	start, err := time.Parse(time.RFC3339, req.Start)
	if err != nil {
		writeError(w, http.StatusBadRequest, "start must be RFC3339 timestamp")
		return
	}
	end, err := time.Parse(time.RFC3339, req.End)
	if err != nil {
		writeError(w, http.StatusBadRequest, "end must be RFC3339 timestamp")
		return
	}

	device, err := s.store.GetDevice(r.Context(), id)
	if errors.Is(err, store.ErrNotFound) {
		writeError(w, http.StatusNotFound, "device not found")
		return
	}
	if err != nil {
		writeError(w, http.StatusInternalServerError, "failed to get device")
		return
	}

	segments, err := s.newISAPIClient(device).SearchRecordings(r.Context(), req.ChannelNo, start, end)
	if errors.Is(err, isapi.ErrUnauthorized) {
		writeError(w, http.StatusUnauthorized, "device rejected credentials")
		return
	}
	if err != nil {
		log.Printf("[api] search failed device=%d channel=%d: %v", id, req.ChannelNo, err)
		writeError(w, http.StatusBadGateway, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, segments)
}

type ptzRequest struct {
	ChannelNo int `json:"channel_no"`
	Pan       int `json:"pan"`
	Tilt      int `json:"tilt"`
	Zoom      int `json:"zoom"`
}

func (s *Server) handlePTZ(w http.ResponseWriter, r *http.Request) {
	id, ok := parseID(w, r)
	if !ok {
		return
	}
	var req ptzRequest
	if err := decodeJSON(r, &req); err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	if req.ChannelNo <= 0 {
		writeError(w, http.StatusBadRequest, "channel_no must be positive")
		return
	}

	device, err := s.store.GetDevice(r.Context(), id)
	if errors.Is(err, store.ErrNotFound) {
		writeError(w, http.StatusNotFound, "device not found")
		return
	}
	if err != nil {
		writeError(w, http.StatusInternalServerError, "failed to get device")
		return
	}

	err = s.newISAPIClient(device).ControlPTZ(r.Context(), req.ChannelNo, req.Pan, req.Tilt, req.Zoom)
	if errors.Is(err, isapi.ErrUnauthorized) {
		writeError(w, http.StatusUnauthorized, "device rejected credentials")
		return
	}
	if err != nil {
		writeError(w, http.StatusBadGateway, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, map[string]string{"status": "ok"})
}

func (s *Server) handleDownloadRecording(w http.ResponseWriter, r *http.Request) {
	id, ok := parseID(w, r)
	if !ok {
		return
	}
	playbackURI := strings.TrimSpace(r.URL.Query().Get("playback_uri"))
	if playbackURI == "" {
		writeError(w, http.StatusBadRequest, "playback_uri query parameter is required")
		return
	}

	device, err := s.store.GetDevice(r.Context(), id)
	if errors.Is(err, store.ErrNotFound) {
		writeError(w, http.StatusNotFound, "device not found")
		return
	}
	if err != nil {
		writeError(w, http.StatusInternalServerError, "failed to get device")
		return
	}

	body, contentType, err := s.newISAPIClient(device).DownloadRecording(r.Context(), playbackURI)
	if errors.Is(err, isapi.ErrUnauthorized) {
		writeError(w, http.StatusUnauthorized, "device rejected credentials")
		return
	}
	if err != nil {
		writeError(w, http.StatusBadGateway, err.Error())
		return
	}
	defer body.Close()

	if contentType == "" {
		contentType = "application/octet-stream"
	}
	filename := strings.TrimSpace(r.URL.Query().Get("filename"))
	if filename == "" {
		filename = fmt.Sprintf("device_%d_recording.mp4", id)
	}
	filename = strings.NewReplacer(`"`, "", "\r", "", "\n", "").Replace(filename)

	w.Header().Set("Content-Type", contentType)
	w.Header().Set("Content-Disposition", fmt.Sprintf(`attachment; filename="%s"`, filename))
	w.WriteHeader(http.StatusOK)
	_, _ = io.Copy(w, body)
}

func (s *Server) resolveStreamTarget(r *http.Request) (streamKey, rtspURL string, maxDur time.Duration, err error) {
	q := r.URL.Query()
	deviceID, err := strconv.ParseInt(q.Get("device_id"), 10, 64)
	if err != nil || deviceID <= 0 {
		return "", "", 0, errors.New("invalid device_id")
	}
	channelNo, err := strconv.Atoi(q.Get("channel"))
	if err != nil || channelNo <= 0 {
		return "", "", 0, errors.New("invalid channel")
	}

	device, err := s.store.GetDevice(r.Context(), deviceID)
	if err != nil {
		return "", "", 0, err
	}

	mode := strings.ToLower(strings.TrimSpace(q.Get("mode")))
	if mode == "playback" {
		if rawURI := strings.TrimSpace(q.Get("playback_uri")); rawURI != "" {
			rtspURL, err = media.InjectCredentials(rawURI, device)
			if err != nil {
				return "", "", 0, err
			}
			streamKey = fmt.Sprintf("playback:%d:%d:%s", deviceID, channelNo, rawURI)
			return streamKey, rtspURL, 0, nil
		}
		start, err := time.Parse(time.RFC3339, q.Get("start"))
		if err != nil {
			return "", "", 0, errors.New("start must be RFC3339 timestamp")
		}
		end, err := time.Parse(time.RFC3339, q.Get("end"))
		if err != nil {
			return "", "", 0, errors.New("end must be RFC3339 timestamp")
		}
		rtspURL, err = media.BuildPlaybackRTSPURL(device, channelNo, start, end)
		if err != nil {
			return "", "", 0, err
		}
		streamKey = fmt.Sprintf("playback:%d:%d:%s:%s", deviceID, channelNo, start.UTC().Format(time.RFC3339), end.UTC().Format(time.RFC3339))
		return streamKey, rtspURL, end.Sub(start), nil
	}

	streamKind := strings.ToLower(strings.TrimSpace(q.Get("stream")))
	if streamKind != "sub" {
		streamKind = "main"
	}
	rtspURL, err = media.BuildLiveRTSPURL(device, channelNo, streamKind)
	if err != nil {
		return "", "", 0, err
	}
	streamKey = fmt.Sprintf("live:%d:%d:%s", deviceID, channelNo, streamKind)
	return streamKey, rtspURL, 0, nil
}

func (s *Server) handleStreamWebRTC(w http.ResponseWriter, r *http.Request) {
	if s.media == nil {
		writeError(w, http.StatusServiceUnavailable, "media gateway is not configured")
		return
	}

	streamKey, rtspURL, _, err := s.resolveStreamTarget(r)
	if errors.Is(err, store.ErrNotFound) {
		writeError(w, http.StatusNotFound, "device not found")
		return
	}
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}

	contentType := strings.ToLower(strings.TrimSpace(r.Header.Get("Content-Type")))
	var offerSDP string
	isJSON := strings.HasPrefix(contentType, "application/json")
	if isJSON {
		var payload struct {
			Type string `json:"type"`
			SDP  string `json:"sdp"`
		}
		if err := decodeJSON(r, &payload); err != nil {
			writeError(w, http.StatusBadRequest, err.Error())
			return
		}
		offerSDP = payload.SDP
	} else {
		raw, err := io.ReadAll(io.LimitReader(r.Body, 1<<20))
		if err != nil {
			writeError(w, http.StatusBadRequest, "failed to read SDP offer")
			return
		}
		offerSDP = string(raw)
	}

	answerSDP, err := s.media.ExchangeWebRTC(r.Context(), streamKey, rtspURL, offerSDP)
	if err != nil {
		writeError(w, http.StatusBadGateway, err.Error())
		return
	}

	if isJSON {
		writeJSON(w, http.StatusOK, map[string]string{
			"type": "answer",
			"sdp":  answerSDP,
		})
		return
	}
	w.Header().Set("Content-Type", "application/sdp")
	w.WriteHeader(http.StatusOK)
	_, _ = io.WriteString(w, answerSDP)
}

func (s *Server) handleStreamMSE(w http.ResponseWriter, r *http.Request) {
	if s.media == nil {
		writeError(w, http.StatusServiceUnavailable, "media gateway is not configured")
		return
	}

	streamKey, rtspURL, _, err := s.resolveStreamTarget(r)
	if errors.Is(err, store.ErrNotFound) {
		writeError(w, http.StatusNotFound, "device not found")
		return
	}
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}

	wsConn, err := s.wsUpgrader.Upgrade(w, r, nil)
	if err != nil {
		return
	}
	defer wsConn.Close()

	codecs := r.URL.Query().Get("codecs")
	if err := s.media.StreamMSE(r.Context(), streamKey, rtspURL, codecs, wsConn); err != nil {
		log.Printf("[mse] error key=%s: %v", streamKey, err)
		_ = wsConn.WriteJSON(map[string]string{"type": "error", "value": err.Error()})
	}
}

func (s *Server) handleStreamMP4(w http.ResponseWriter, r *http.Request) {
	if s.media == nil {
		writeError(w, http.StatusServiceUnavailable, "media gateway is not configured")
		return
	}

	streamKey, rtspURL, playbackDur, err := s.resolveStreamTarget(r)
	if errors.Is(err, store.ErrNotFound) {
		writeError(w, http.StatusNotFound, "device not found")
		return
	}
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}

	filename := strings.TrimSpace(r.URL.Query().Get("filename"))
	var maxDur time.Duration
	if rawDur := strings.TrimSpace(r.URL.Query().Get("duration")); rawDur != "" {
		d, err := time.ParseDuration(rawDur)
		if err != nil || d <= 0 {
			writeError(w, http.StatusBadRequest, "invalid duration")
			return
		}
		maxDur = d
	} else if filename != "" && playbackDur > 0 {
		maxDur = playbackDur
	}

	if err := s.media.StreamMP4(r.Context(), w, streamKey, rtspURL, filename, maxDur); err != nil {
		writeError(w, http.StatusBadGateway, err.Error())
		return
	}
}

func (s *Server) handleAlertsStream(w http.ResponseWriter, r *http.Request) {
	flusher, ok := w.(http.Flusher)
	if !ok {
		writeError(w, http.StatusInternalServerError, "streaming unsupported")
		return
	}

	var devices []model.Device
	if rawID := strings.TrimSpace(r.URL.Query().Get("device_id")); rawID != "" {
		id, err := strconv.ParseInt(rawID, 10, 64)
		if err != nil || id <= 0 {
			writeError(w, http.StatusBadRequest, "invalid device_id")
			return
		}
		dev, err := s.store.GetDevice(r.Context(), id)
		if errors.Is(err, store.ErrNotFound) {
			writeError(w, http.StatusNotFound, "device not found")
			return
		}
		if err != nil {
			writeError(w, http.StatusInternalServerError, "failed to get device")
			return
		}
		devices = []model.Device{dev}
	} else {
		var err error
		devices, err = s.store.ListDevices(r.Context())
		if err != nil {
			writeError(w, http.StatusInternalServerError, "failed to list devices")
			return
		}
	}

	w.Header().Set("Content-Type", "text/event-stream")
	w.Header().Set("Cache-Control", "no-cache")
	w.Header().Set("Connection", "keep-alive")
	w.WriteHeader(http.StatusOK)
	flusher.Flush()

	if len(devices) == 0 {
		return
	}

	events := make(chan isapi.AlertEvent, 64)
	var wg sync.WaitGroup
	ctx, cancel := context.WithCancel(r.Context())
	defer cancel()

	for _, dev := range devices {
		wg.Add(1)
		go func(d model.Device) {
			defer wg.Done()
			err := s.newISAPIClient(d).StreamAlerts(ctx, func(ev isapi.AlertEvent) {
				select {
				case events <- ev:
				case <-ctx.Done():
				}
			})
			if err != nil && ctx.Err() == nil {
				select {
				case events <- isapi.AlertEvent{
					DeviceID:         d.ID,
					DeviceName:       d.Name,
					EventType:        "connection_error",
					EventState:       "active",
					EventDescription: err.Error(),
					DateTime:         time.Now().UTC().Format(time.RFC3339),
				}:
				case <-ctx.Done():
				}
			}
		}(dev)
	}

	go func() {
		wg.Wait()
		close(events)
	}()

	keepalive := time.NewTicker(15 * time.Second)
	defer keepalive.Stop()

	for {
		select {
		case <-ctx.Done():
			return
		case <-keepalive.C:
			_, _ = io.WriteString(w, ": keepalive\n\n")
			flusher.Flush()
		case ev, open := <-events:
			if !open {
				return
			}
			payload, err := json.Marshal(ev)
			if err != nil {
				continue
			}
			_, _ = fmt.Fprintf(w, "event: alert\ndata: %s\n\n", payload)
			flusher.Flush()
		}
	}
}

func (s *Server) handleListCloudAccounts(w http.ResponseWriter, r *http.Request) {
	accounts, err := s.store.ListCloudAccounts(r.Context())
	if err != nil {
		writeError(w, http.StatusInternalServerError, "failed to list cloud accounts")
		return
	}
	writeJSON(w, http.StatusOK, accounts)
}

type hikConnectLoginRequest struct {
	Account  string `json:"account"`
	Password string `json:"password"`
	AuthCode string `json:"auth_code,omitempty"`
	BaseURL  string `json:"base_url,omitempty"`
}

func (s *Server) handleHikConnectLogin(w http.ResponseWriter, r *http.Request) {
	var req hikConnectLoginRequest
	if err := decodeJSON(r, &req); err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	if strings.TrimSpace(req.Account) == "" || req.Password == "" {
		writeError(w, http.StatusBadRequest, "account and password are required")
		return
	}

	provider := s.newCloudProvider(req.BaseURL)
	res, err := provider.Login(r.Context(), req.Account, req.Password, req.AuthCode)
	if errors.Is(err, hikconnect.ErrVerificationRequired) {
		writeError(w, http.StatusPreconditionRequired, err.Error())
		return
	}
	if err != nil {
		writeError(w, http.StatusBadGateway, err.Error())
		return
	}

	saved, err := s.store.UpsertCloudAccount(r.Context(), model.CloudAccount{
		Provider:         "hikconnect",
		Account:          strings.TrimSpace(req.Account),
		BaseURL:          res.BaseURL,
		SessionID:        res.SessionID,
		RefreshSessionID: res.RefreshSessionID,
		UserID:           res.UserID,
		ExpiresAt:        res.ExpiresAt,
	})
	if err != nil {
		writeError(w, http.StatusInternalServerError, "failed to save cloud account")
		return
	}
	writeJSON(w, http.StatusOK, saved)
}

type syncCloudRequest struct {
	DeviceUsername string `json:"device_username,omitempty"`
	DevicePassword string `json:"device_password,omitempty"`
}

func (s *Server) handleSyncCloudAccount(w http.ResponseWriter, r *http.Request) {
	id, ok := parseID(w, r)
	if !ok {
		return
	}
	var req syncCloudRequest
	if r.ContentLength > 0 {
		if err := decodeJSON(r, &req); err != nil {
			writeError(w, http.StatusBadRequest, err.Error())
			return
		}
	}

	acc, err := s.store.GetCloudAccount(r.Context(), id)
	if errors.Is(err, store.ErrNotFound) {
		writeError(w, http.StatusNotFound, "cloud account not found")
		return
	}
	if err != nil {
		writeError(w, http.StatusInternalServerError, "failed to get cloud account")
		return
	}

	cloudDevs, err := s.newCloudProvider(acc.BaseURL).ListDevices(r.Context(), acc.SessionID)
	if errors.Is(err, hikconnect.ErrSessionExpired) {
		writeError(w, http.StatusUnauthorized, err.Error())
		return
	}
	if err != nil {
		writeError(w, http.StatusBadGateway, err.Error())
		return
	}

	defaultUser := strings.TrimSpace(req.DeviceUsername)
	if defaultUser == "" {
		defaultUser = "admin"
	}

	synced := make([]model.Device, 0, len(cloudDevs))
	for _, cd := range cloudDevs {
		host, httpPort, rtspPort := hikconnect.ResolveConnectTarget(cd)
		if host == "" {
			continue
		}
		name := strings.TrimSpace(cd.Name)
		if name == "" {
			name = cd.DeviceSerial
		}
		dev, err := s.store.UpsertCloudDevice(r.Context(), model.DeviceInput{
			Name:           name,
			Host:           host,
			HTTPPort:       httpPort,
			RTSPPort:       rtspPort,
			Username:       defaultUser,
			Password:       req.DevicePassword,
			DeviceType:     hikconnect.MapDeviceType(cd.DeviceType),
			Source:         "hikconnect",
			SerialNo:       cd.DeviceSerial,
			CloudAccountID: acc.ID,
		})
		if err != nil {
			writeError(w, http.StatusInternalServerError, "failed to save synced device")
			return
		}

		if len(cd.ChannelInfos) > 0 {
			channels := make([]model.Channel, 0, len(cd.ChannelInfos))
			for _, cc := range cd.ChannelInfos {
				if cc.ChannelNo <= 0 {
					continue
				}
				chName := strings.TrimSpace(cc.ChannelName)
				if chName == "" {
					chName = fmt.Sprintf("Camera %d", cc.ChannelNo)
				}
				channels = append(channels, model.Channel{
					DeviceID:     dev.ID,
					ChannelNo:    cc.ChannelNo,
					Name:         chName,
					Enabled:      cc.Status != 0,
					MainStreamID: cc.ChannelNo*100 + 1,
					SubStreamID:  cc.ChannelNo*100 + 2,
				})
			}
			if len(channels) > 0 {
				_ = s.store.ReplaceChannels(r.Context(), dev.ID, channels)
			}
		}
		synced = append(synced, dev)
	}
	writeJSON(w, http.StatusOK, synced)
}

func (s *Server) handleDeleteCloudAccount(w http.ResponseWriter, r *http.Request) {
	id, ok := parseID(w, r)
	if !ok {
		return
	}
	err := s.store.DeleteCloudAccount(r.Context(), id)
	if errors.Is(err, store.ErrNotFound) {
		writeError(w, http.StatusNotFound, "cloud account not found")
		return
	}
	if err != nil {
		writeError(w, http.StatusInternalServerError, "failed to delete cloud account")
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func parseID(w http.ResponseWriter, r *http.Request) (int64, bool) {
	raw := r.PathValue("id")
	id, err := strconv.ParseInt(raw, 10, 64)
	if err != nil || id <= 0 {
		writeError(w, http.StatusBadRequest, "invalid device id")
		return 0, false
	}
	return id, true
}

func decodeJSON(r *http.Request, dst any) error {
	dec := json.NewDecoder(http.MaxBytesReader(nil, r.Body, 1<<20))
	dec.DisallowUnknownFields()
	if err := dec.Decode(dst); err != nil {
		return errors.New("invalid JSON payload")
	}
	return nil
}

func writeJSON(w http.ResponseWriter, status int, payload any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(payload)
}

func writeError(w http.ResponseWriter, status int, message string) {
	writeJSON(w, status, map[string]string{"error": message})
}

package api

import (
	"bytes"
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/andysu/hik-client/internal/hikconnect"
	"github.com/andysu/hik-client/internal/isapi"
	"github.com/andysu/hik-client/internal/model"
	"github.com/andysu/hik-client/internal/store"
	"github.com/gorilla/websocket"
)

type stubMediaStreamer struct {
	lastKey     string
	lastRTSPURL string
	lastMaxDur  time.Duration
}

func (s *stubMediaStreamer) ExchangeWebRTC(_ context.Context, streamKey, rtspURL, _ string) (string, error) {
	s.lastKey = streamKey
	s.lastRTSPURL = rtspURL
	return "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\n", nil
}

func (s *stubMediaStreamer) StreamMSE(_ context.Context, streamKey, rtspURL, _ string, _ *websocket.Conn) error {
	s.lastKey = streamKey
	s.lastRTSPURL = rtspURL
	return nil
}

func (s *stubMediaStreamer) StreamMP4(_ context.Context, w http.ResponseWriter, streamKey, rtspURL, filename string, maxDuration time.Duration) error {
	s.lastKey = streamKey
	s.lastRTSPURL = rtspURL
	s.lastMaxDur = maxDuration
	w.Header().Set("Content-Type", "video/mp4")
	if filename != "" {
		w.Header().Set("Content-Disposition", `attachment; filename="`+filename+`"`)
	}
	_, _ = io.WriteString(w, "ftypmp42")
	return nil
}

func setupTestServer(t *testing.T) (*Server, *store.Store) {
	t.Helper()
	dbPath := filepath.Join(t.TempDir(), "api_test.db")
	s, err := store.Open(dbPath)
	if err != nil {
		t.Fatalf("Open() error = %v", err)
	}
	t.Cleanup(func() { _ = s.Close() })
	if err := s.Migrate(context.Background()); err != nil {
		t.Fatalf("Migrate() error = %v", err)
	}
	return NewServer(s, &stubMediaStreamer{}), s
}

func TestHealthEndpoint(t *testing.T) {
	srv, _ := setupTestServer(t)
	req := httptest.NewRequest(http.MethodGet, "/api/health", nil)
	rec := httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)

	if rec.Code != http.StatusOK {
		t.Fatalf("expected 200, got %d", rec.Code)
	}
}

func TestDevicesCRUDAPI(t *testing.T) {
	srv, st := setupTestServer(t)

	// 1. Create device
	body := []byte(`{
		"name":"DVR Main",
		"host":"192.168.1.10",
		"username":"admin",
		"password":"secret",
		"device_type":"dvr"
	}`)
	req := httptest.NewRequest(http.MethodPost, "/api/devices", bytes.NewReader(body))
	rec := httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)

	if rec.Code != http.StatusCreated {
		t.Fatalf("expected 201, got %d: %s", rec.Code, rec.Body.String())
	}
	if strings.Contains(rec.Body.String(), "secret") {
		t.Fatalf("password must not be returned in JSON response")
	}

	var created model.Device
	if err := json.Unmarshal(rec.Body.Bytes(), &created); err != nil {
		t.Fatalf("unmarshal created device: %v", err)
	}
	if created.HTTPPort != 80 || created.RTSPPort != 554 {
		t.Fatalf("expected default ports 80/554, got %d/%d", created.HTTPPort, created.RTSPPort)
	}

	// 2. List devices
	req = httptest.NewRequest(http.MethodGet, "/api/devices", nil)
	rec = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("expected 200, got %d", rec.Code)
	}

	// 3. Get single device
	req = httptest.NewRequest(http.MethodGet, "/api/devices/1", nil)
	rec = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("expected 200, got %d", rec.Code)
	}

	// 4. Update device without password
	updBody := []byte(`{
		"name":"DVR Renamed",
		"host":"192.168.1.11",
		"http_port":8443,
		"rtsp_port":554,
		"username":"admin",
		"use_https":true,
		"device_type":"nvr"
	}`)
	req = httptest.NewRequest(http.MethodPut, "/api/devices/1", bytes.NewReader(updBody))
	rec = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("expected 200, got %d: %s", rec.Code, rec.Body.String())
	}
	stored, err := st.GetDevice(context.Background(), 1)
	if err != nil || stored.Password != "secret" || stored.Name != "DVR Renamed" {
		t.Fatalf("unexpected stored device after update: %+v, err=%v", stored, err)
	}

	// 5. List channels (empty initially)
	req = httptest.NewRequest(http.MethodGet, "/api/devices/1/channels", nil)
	rec = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("expected 200, got %d", rec.Code)
	}

	// 6. Delete device
	req = httptest.NewRequest(http.MethodDelete, "/api/devices/1", nil)
	rec = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)
	if rec.Code != http.StatusNoContent {
		t.Fatalf("expected 204, got %d", rec.Code)
	}

	// 7. Get deleted device -> 404
	req = httptest.NewRequest(http.MethodGet, "/api/devices/1", nil)
	rec = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)
	if rec.Code != http.StatusNotFound {
		t.Fatalf("expected 404, got %d", rec.Code)
	}
}

func TestDevicesValidationErrors(t *testing.T) {
	srv, _ := setupTestServer(t)

	// Missing password on create -> 400
	req := httptest.NewRequest(http.MethodPost, "/api/devices", strings.NewReader(`{"name":"A","host":"1.2.3.4","username":"admin"}`))
	rec := httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)
	if rec.Code != http.StatusBadRequest {
		t.Fatalf("expected 400, got %d", rec.Code)
	}

	// Invalid ID -> 400
	req = httptest.NewRequest(http.MethodGet, "/api/devices/abc", nil)
	rec = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)
	if rec.Code != http.StatusBadRequest {
		t.Fatalf("expected 400, got %d", rec.Code)
	}
}

type stubISAPIClient struct{}

func (stubISAPIClient) GetDeviceInfo(_ context.Context) (isapi.DeviceInfo, error) {
	return isapi.DeviceInfo{Model: "DS-7116HQHI", DeviceName: "Main DVR"}, nil
}

func (stubISAPIClient) ListChannels(_ context.Context) ([]model.Channel, error) {
	return []model.Channel{
		{ChannelNo: 1, Name: "Cam 1", Enabled: true, MainStreamID: 101, SubStreamID: 102},
		{ChannelNo: 2, Name: "Cam 2", Enabled: true, MainStreamID: 201, SubStreamID: 202},
	}, nil
}

func (stubISAPIClient) SearchRecordings(_ context.Context, _ int, _, _ time.Time) ([]isapi.RecordingSegment, error) {
	return []isapi.RecordingSegment{
		{TrackID: 101, StartTime: "2026-12-14T08:00:00Z", EndTime: "2026-12-14T08:30:00Z", PlaybackURI: "rtsp://example/101"},
	}, nil
}

func (stubISAPIClient) DownloadRecording(_ context.Context, _ string) (io.ReadCloser, string, error) {
	return io.NopCloser(strings.NewReader("mock-video-bytes")), "video/mp4", nil
}

func (stubISAPIClient) ControlPTZ(_ context.Context, _, _, _, _ int) error {
	return nil
}

func (stubISAPIClient) StreamAlerts(_ context.Context, onEvent func(isapi.AlertEvent)) error {
	onEvent(isapi.AlertEvent{
		DeviceID:   1,
		DeviceName: "HQHI",
		ChannelID:  2,
		EventType:  "VMD",
		EventState: "active",
		DateTime:   "2026-12-14T15:00:00Z",
	})
	return nil
}

func TestDeviceISAPIEndpoints(t *testing.T) {
	srv, st := setupTestServer(t)
	srv.newISAPIClient = func(_ model.Device) ISAPIClient {
		return stubISAPIClient{}
	}

	dev, err := st.CreateDevice(context.Background(), model.DeviceInput{
		Name:       "HQHI",
		Host:       "192.168.1.20",
		HTTPPort:   80,
		RTSPPort:   554,
		Username:   "admin",
		Password:   "pass",
		DeviceType: "dvr",
	})
	if err != nil {
		t.Fatalf("CreateDevice() error = %v", err)
	}

	// Info
	req := httptest.NewRequest(http.MethodGet, "/api/devices/1/info", nil)
	rec := httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)
	if rec.Code != http.StatusOK || !strings.Contains(rec.Body.String(), "DS-7116HQHI") {
		t.Fatalf("unexpected info response: %d %s", rec.Code, rec.Body.String())
	}

	// Sync channels
	req = httptest.NewRequest(http.MethodPost, "/api/devices/1/sync", nil)
	rec = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("sync failed: %d %s", rec.Code, rec.Body.String())
	}
	saved, err := st.ListChannels(context.Background(), dev.ID)
	if err != nil || len(saved) != 2 {
		t.Fatalf("expected 2 synced channels, got %d (err=%v)", len(saved), err)
	}

	// Search recordings
	req = httptest.NewRequest(http.MethodPost, "/api/devices/1/search", strings.NewReader(`{"channel_no":1,"start":"2026-12-14T08:00:00Z","end":"2026-12-14T09:00:00Z"}`))
	rec = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)
	if rec.Code != http.StatusOK || !strings.Contains(rec.Body.String(), "rtsp://example/101") {
		t.Fatalf("unexpected search response: %d %s", rec.Code, rec.Body.String())
	}

	// PTZ
	req = httptest.NewRequest(http.MethodPost, "/api/devices/1/ptz", strings.NewReader(`{"channel_no":1,"pan":50,"tilt":0,"zoom":0}`))
	rec = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("ptz failed: %d %s", rec.Code, rec.Body.String())
	}

	// ISAPI Download
	req = httptest.NewRequest(http.MethodGet, "/api/devices/1/download?playback_uri=rtsp://example/101&filename=clip.mp4", nil)
	rec = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)
	if rec.Code != http.StatusOK || rec.Body.String() != "mock-video-bytes" {
		t.Fatalf("download failed: %d %s", rec.Code, rec.Body.String())
	}
	if !strings.Contains(rec.Header().Get("Content-Disposition"), "clip.mp4") {
		t.Fatalf("missing Content-Disposition filename: %q", rec.Header().Get("Content-Disposition"))
	}
}

func TestMediaStreamingEndpoints(t *testing.T) {
	srv, st := setupTestServer(t)
	mediaStub := srv.media.(*stubMediaStreamer)

	_, err := st.CreateDevice(context.Background(), model.DeviceInput{
		Name:       "DVR",
		Host:       "192.168.1.64",
		HTTPPort:   80,
		RTSPPort:   554,
		Username:   "admin",
		Password:   "pass",
		DeviceType: "dvr",
	})
	if err != nil {
		t.Fatalf("CreateDevice() error = %v", err)
	}

	// Live WebRTC JSON SDP exchange
	req := httptest.NewRequest(http.MethodPost, "/api/streams/webrtc?device_id=1&channel=2&stream=sub", strings.NewReader(`{"type":"offer","sdp":"v=0"}`))
	req.Header.Set("Content-Type", "application/json")
	rec := httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)
	if rec.Code != http.StatusOK || !strings.Contains(rec.Body.String(), "answer") {
		t.Fatalf("webrtc failed: %d %s", rec.Code, rec.Body.String())
	}
	if mediaStub.lastKey != "live:1:2:sub" || !strings.Contains(mediaStub.lastRTSPURL, "/Streaming/Channels/202") {
		t.Fatalf("unexpected resolved live stream: key=%q url=%q", mediaStub.lastKey, mediaStub.lastRTSPURL)
	}

	// Playback MP4 export with automatic duration from start/end
	req = httptest.NewRequest(http.MethodGet, "/api/streams/mp4?device_id=1&channel=1&mode=playback&start=2026-12-14T08:00:00Z&end=2026-12-14T08:05:00Z&filename=archive.mp4", nil)
	rec = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)
	if rec.Code != http.StatusOK || rec.Body.String() != "ftypmp42" {
		t.Fatalf("mp4 playback export failed: %d %s", rec.Code, rec.Body.String())
	}
	if mediaStub.lastMaxDur != 5*time.Minute {
		t.Fatalf("expected 5m playback duration, got %v", mediaStub.lastMaxDur)
	}
	if !strings.Contains(mediaStub.lastRTSPURL, "/Streaming/tracks/101") {
		t.Fatalf("unexpected playback rtsp url: %q", mediaStub.lastRTSPURL)
	}
}

func TestAlertsSSEEndpointAndStaticMount(t *testing.T) {
	srv, st := setupTestServer(t)
	srv.newISAPIClient = func(_ model.Device) ISAPIClient {
		return stubISAPIClient{}
	}

	_, err := st.CreateDevice(context.Background(), model.DeviceInput{
		Name:       "HQHI",
		Host:       "192.168.1.20",
		HTTPPort:   80,
		RTSPPort:   554,
		Username:   "admin",
		Password:   "pass",
		DeviceType: "dvr",
	})
	if err != nil {
		t.Fatalf("CreateDevice() error = %v", err)
	}

	req := httptest.NewRequest(http.MethodGet, "/api/alerts/stream?device_id=1", nil)
	rec := httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)

	if rec.Code != http.StatusOK {
		t.Fatalf("expected 200, got %d", rec.Code)
	}
	if ct := rec.Header().Get("Content-Type"); !strings.Contains(ct, "text/event-stream") {
		t.Fatalf("expected text/event-stream, got %q", ct)
	}
	body := rec.Body.String()
	if !strings.Contains(body, "event: alert") || !strings.Contains(body, `"event_type":"VMD"`) {
		t.Fatalf("unexpected SSE body: %q", body)
	}

	// Test static mount with SPA fallback
	staticDir := t.TempDir()
	if err := os.WriteFile(filepath.Join(staticDir, "index.html"), []byte("<html>hik-client</html>"), 0o644); err != nil {
		t.Fatalf("write index.html: %v", err)
	}
	srv.MountStatic(staticDir)

	req = httptest.NewRequest(http.MethodGet, "/live", nil)
	rec = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)
	if rec.Code != http.StatusOK || !strings.Contains(rec.Body.String(), "hik-client") {
		t.Fatalf("expected SPA fallback index.html, got %d %q", rec.Code, rec.Body.String())
	}
}

type stubCloudProvider struct{}

func (stubCloudProvider) Login(_ context.Context, _, _, _ string) (hikconnect.LoginResult, error) {
	return hikconnect.LoginResult{
		SessionID: "cloud-sess-1",
		UserID:    "u1",
		BaseURL:   "https://apiieu.hik-connect.com",
		ExpiresAt: time.Now().Add(24 * time.Hour),
	}, nil
}

func (stubCloudProvider) ListDevices(_ context.Context, _ string) ([]hikconnect.CloudDevice, error) {
	return []hikconnect.CloudDevice{
		{
			DeviceSerial: "SER999",
			Name:         "Remote NVR",
			DeviceType:   "DS-7616NI-K2",
			DDNS: hikconnect.CloudDDNS{
				Domain:       "remote.dyndns.org",
				DDNSHTTPPort: 8081,
				DDNSRTSPPort: 1554,
			},
			ChannelInfos: []hikconnect.CloudChannel{
				{ChannelNo: 1, ChannelName: "Lobby", Status: 1},
			},
		},
	}, nil
}

func TestHikConnectCloudEndpoints(t *testing.T) {
	srv, st := setupTestServer(t)
	srv.newCloudProvider = func(_ string) hikconnect.Provider {
		return stubCloudProvider{}
	}

	// 1. Login
	req := httptest.NewRequest(http.MethodPost, "/api/cloud/hikconnect/login", strings.NewReader(`{"account":"user@test.com","password":"pw"}`))
	rec := httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("login failed: %d %s", rec.Code, rec.Body.String())
	}
	if strings.Contains(rec.Body.String(), "cloud-sess-1") {
		t.Fatalf("session_id must not leak in JSON response")
	}

	// 2. Sync devices
	req = httptest.NewRequest(http.MethodPost, "/api/cloud/accounts/1/sync", strings.NewReader(`{"device_username":"admin","device_password":"cam-pass"}`))
	rec = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)
	if rec.Code != http.StatusOK || !strings.Contains(rec.Body.String(), "remote.dyndns.org") {
		t.Fatalf("sync failed: %d %s", rec.Code, rec.Body.String())
	}

	chs, err := st.ListChannels(context.Background(), 1)
	if err != nil || len(chs) != 1 || chs[0].Name != "Lobby" {
		t.Fatalf("expected 1 synced cloud channel, got %+v err=%v", chs, err)
	}

	// 3. List accounts
	req = httptest.NewRequest(http.MethodGet, "/api/cloud/accounts", nil)
	rec = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)
	if rec.Code != http.StatusOK || !strings.Contains(rec.Body.String(), "user@test.com") {
		t.Fatalf("list accounts failed: %d %s", rec.Code, rec.Body.String())
	}

	// 4. Delete account
	req = httptest.NewRequest(http.MethodDelete, "/api/cloud/accounts/1", nil)
	rec = httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)
	if rec.Code != http.StatusNoContent {
		t.Fatalf("delete account failed: %d", rec.Code)
	}
}

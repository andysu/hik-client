package api

import (
	"bytes"
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"

	"github.com/andysu/hik-client/internal/model"
	"github.com/andysu/hik-client/internal/store"
)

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
	return NewServer(s), s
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

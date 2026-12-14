package api

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"strconv"
	"time"

	"github.com/andysu/hik-client/internal/isapi"
	"github.com/andysu/hik-client/internal/model"
	"github.com/andysu/hik-client/internal/store"
)

// ISAPIClient defines device operations needed by the HTTP API.
type ISAPIClient interface {
	GetDeviceInfo(ctx context.Context) (isapi.DeviceInfo, error)
	ListChannels(ctx context.Context) ([]model.Channel, error)
	SearchRecordings(ctx context.Context, channelNo int, start, end time.Time) ([]isapi.RecordingSegment, error)
	ControlPTZ(ctx context.Context, channelNo int, pan, tilt, zoom int) error
}

// Server exposes REST API endpoints backed by Store.
type Server struct {
	store          *store.Store
	mux            *http.ServeMux
	newISAPIClient func(model.Device) ISAPIClient
}

// NewServer creates a configured HTTP handler for the backend API.
func NewServer(s *store.Store) *Server {
	srv := &Server{
		store: s,
		mux:   http.NewServeMux(),
		newISAPIClient: func(d model.Device) ISAPIClient {
			return isapi.NewClient(d)
		},
	}
	srv.routes()
	return srv
}

// Handler returns the root HTTP handler.
func (s *Server) Handler() http.Handler {
	return s.mux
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
	s.mux.HandleFunc("POST /api/devices/{id}/ptz", s.handlePTZ)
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

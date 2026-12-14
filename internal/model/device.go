package model

import (
	"errors"
	"strings"
	"time"
)

// Device represents a stored Hikvision DVR, NVR, or IP camera.
// Password is never serialized to JSON responses.
type Device struct {
	ID         int64     `json:"id"`
	Name       string    `json:"name"`
	Host       string    `json:"host"`
	HTTPPort   int       `json:"http_port"`
	RTSPPort   int       `json:"rtsp_port"`
	Username   string    `json:"username"`
	Password   string    `json:"-"`
	UseHTTPS   bool      `json:"use_https"`
	DeviceType string    `json:"device_type"`
	CreatedAt  time.Time `json:"created_at"`
	UpdatedAt  time.Time `json:"updated_at"`
}

// DeviceInput represents payload for creating or updating a device.
type DeviceInput struct {
	Name       string `json:"name"`
	Host       string `json:"host"`
	HTTPPort   int    `json:"http_port"`
	RTSPPort   int    `json:"rtsp_port"`
	Username   string `json:"username"`
	Password   string `json:"password"`
	UseHTTPS   bool   `json:"use_https"`
	DeviceType string `json:"device_type"`
}

// NormalizeAndValidate applies default ports/types and checks required fields.
func (in *DeviceInput) NormalizeAndValidate(requirePassword bool) error {
	in.Name = strings.TrimSpace(in.Name)
	in.Host = strings.TrimSpace(in.Host)
	in.Username = strings.TrimSpace(in.Username)
	in.DeviceType = strings.ToLower(strings.TrimSpace(in.DeviceType))

	if in.Name == "" {
		return errors.New("device name is required")
	}
	if in.Host == "" {
		return errors.New("device host is required")
	}
	if in.Username == "" {
		return errors.New("device username is required")
	}
	if requirePassword && in.Password == "" {
		return errors.New("device password is required")
	}

	if in.HTTPPort == 0 {
		if in.UseHTTPS {
			in.HTTPPort = 443
		} else {
			in.HTTPPort = 80
		}
	}
	if in.HTTPPort < 1 || in.HTTPPort > 65535 {
		return errors.New("http_port must be between 1 and 65535")
	}

	if in.RTSPPort == 0 {
		in.RTSPPort = 554
	}
	if in.RTSPPort < 1 || in.RTSPPort > 65535 {
		return errors.New("rtsp_port must be between 1 and 65535")
	}

	if in.DeviceType == "" {
		in.DeviceType = "dvr"
	}
	switch in.DeviceType {
	case "dvr", "nvr", "ipc":
	default:
		return errors.New("device_type must be one of: dvr, nvr, ipc")
	}

	return nil
}

// Channel represents a video input channel belonging to a Device.
type Channel struct {
	ID            int64  `json:"id"`
	DeviceID      int64  `json:"device_id"`
	ChannelNo     int    `json:"channel_no"`
	Name          string `json:"name"`
	Enabled       bool   `json:"enabled"`
	MainStreamID  int    `json:"main_stream_id"`
	SubStreamID   int    `json:"sub_stream_id"`
	HasPTZ        bool   `json:"has_ptz"`
}

package media

import (
	"errors"
	"fmt"
	"net/url"
	"strings"
	"time"

	"github.com/andysu/hik-client/internal/model"
)

// BuildLiveRTSPURL builds a Hikvision RTSP Live URL for the given channel and stream ("main" or "sub").
func BuildLiveRTSPURL(dev model.Device, channelNo int, streamKind string) (string, error) {
	if channelNo <= 0 {
		return "", errors.New("channelNo must be positive")
	}
	sub := 1
	if strings.EqualFold(strings.TrimSpace(streamKind), "sub") {
		sub = 2
	}
	streamID := channelNo*100 + sub
	u := &url.URL{
		Scheme: "rtsp",
		User:   url.UserPassword(dev.Username, dev.Password),
		Host:   fmt.Sprintf("%s:%d", dev.Host, dev.RTSPPort),
		Path:   fmt.Sprintf("/Streaming/Channels/%d", streamID),
	}
	return u.String(), nil
}

// BuildPlaybackRTSPURL builds a Hikvision RTSP Playback URL for [start, end] in UTC.
func BuildPlaybackRTSPURL(dev model.Device, channelNo int, start, end time.Time) (string, error) {
	if channelNo <= 0 {
		return "", errors.New("channelNo must be positive")
	}
	if !end.After(start) {
		return "", errors.New("end time must be after start time")
	}
	trackID := channelNo*100 + 1
	q := url.Values{}
	q.Set("starttime", start.UTC().Format("20060102t150405z"))
	q.Set("endtime", end.UTC().Format("20060102t150405z"))

	u := &url.URL{
		Scheme:   "rtsp",
		User:     url.UserPassword(dev.Username, dev.Password),
		Host:     fmt.Sprintf("%s:%d", dev.Host, dev.RTSPPort),
		Path:     fmt.Sprintf("/Streaming/tracks/%d", trackID),
		RawQuery: q.Encode(),
	}
	return u.String(), nil
}

// InjectCredentials ensures an RTSP playbackURI returned by ISAPI carries device credentials and port.
func InjectCredentials(rawURI string, dev model.Device) (string, error) {
	u, err := url.Parse(strings.TrimSpace(rawURI))
	if err != nil {
		return "", fmt.Errorf("parse rtsp uri: %w", err)
	}
	if u.Scheme != "rtsp" && u.Scheme != "rtsps" {
		return "", fmt.Errorf("unsupported uri scheme: %s", u.Scheme)
	}
	if u.User == nil {
		u.User = url.UserPassword(dev.Username, dev.Password)
	}
	if u.Port() == "" && dev.RTSPPort > 0 {
		u.Host = fmt.Sprintf("%s:%d", u.Hostname(), dev.RTSPPort)
	}
	return u.String(), nil
}

package hikconnect

import (
	"context"
	"crypto/md5"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strings"
	"time"
)

// DefaultBaseURL is the global Hik-Connect API entry point.
const DefaultBaseURL = "https://api.hik-connect.com"

var (
	// ErrVerificationRequired indicates 2FA / verification code is required by Hik-Connect.
	ErrVerificationRequired = errors.New("hik-connect verification code required")
	// ErrSessionExpired indicates the stored Hik-Connect session is no longer valid.
	ErrSessionExpired = errors.New("hik-connect session expired")
)

// LoginResult holds session credentials and regional API domain returned by Hik-Connect.
type LoginResult struct {
	SessionID        string
	RefreshSessionID string
	UserID           string
	BaseURL          string
	ExpiresAt        time.Time
}

// CloudChannel represents a channel entry returned by Hik-Connect device listing.
type CloudChannel struct {
	ChannelNo   int    `json:"channelNo"`
	ChannelName string `json:"channelName"`
	Status      int    `json:"status"`
}

// CloudDDNS holds DDNS host and forwarded ports if configured on the device.
type CloudDDNS struct {
	Domain       string `json:"domain"`
	DDNSHTTPPort int    `json:"ddnsHttpPort"`
	DDNSRTSPPort int    `json:"ddnsRtspPort"`
}

// CloudDevice represents a DVR/NVR/IPC registered in a Hik-Connect account.
type CloudDevice struct {
	DeviceSerial     string         `json:"deviceSerial"`
	Name             string         `json:"name"`
	DeviceType       string         `json:"deviceType"`
	Version          string         `json:"version"`
	Status           int            `json:"status"`
	LocalIP          string         `json:"localIp"`
	LocalHTTPPort    int            `json:"localHttpPort"`
	LocalRTSPPort    int            `json:"localRtspPort"`
	ExternalIP       string         `json:"externalIp"`
	ExternalHTTPPort int            `json:"externalHttpPort"`
	ExternalRTSPPort int            `json:"externalRtspPort"`
	DDNS             CloudDDNS      `json:"ddns"`
	ChannelInfos     []CloudChannel `json:"channelInfos"`
}

// Provider abstracts Hik-Connect cloud operations for testability.
type Provider interface {
	Login(ctx context.Context, account, password, authCode string) (LoginResult, error)
	ListDevices(ctx context.Context, sessionID string) ([]CloudDevice, error)
}

// Client communicates with the Hik-Connect cloud REST API.
type Client struct {
	baseURL    string
	httpClient *http.Client
}

// NewClient creates a Hik-Connect client targeting baseURL (defaults to DefaultBaseURL).
func NewClient(baseURL string) *Client {
	baseURL = strings.TrimRight(strings.TrimSpace(baseURL), "/")
	if baseURL == "" {
		baseURL = DefaultBaseURL
	}
	return &Client{
		baseURL: baseURL,
		httpClient: &http.Client{
			Timeout: 15 * time.Second,
		},
	}
}

type apiMeta struct {
	Code    int    `json:"code"`
	Message string `json:"message"`
}

type loginResponse struct {
	Meta      apiMeta `json:"meta"`
	LoginArea struct {
		APIDomain string `json:"apiDomain"`
	} `json:"loginArea"`
	LoginSession struct {
		SessionID        string `json:"sessionId"`
		RefreshSessionID string `json:"refreshSessionId"`
		ExpireTime       int64  `json:"expireTime"`
	} `json:"loginSession"`
	LoginUser struct {
		UserID string `json:"userId"`
	} `json:"loginUser"`
}

// Login authenticates against Hik-Connect and follows regional domain redirects automatically.
func (c *Client) Login(ctx context.Context, account, password, authCode string) (LoginResult, error) {
	account = strings.TrimSpace(account)
	if account == "" || password == "" {
		return LoginResult{}, errors.New("account and password are required")
	}

	res, err := c.loginOnce(ctx, account, password, authCode)
	if err != nil {
		return LoginResult{}, err
	}

	// Code 1015 instructs the client to switch to the user's regional apiDomain.
	if res.Meta.Code == 1015 && res.LoginArea.APIDomain != "" {
		domain := strings.TrimRight(strings.TrimSpace(res.LoginArea.APIDomain), "/")
		if !strings.HasPrefix(domain, "http://") && !strings.HasPrefix(domain, "https://") {
			domain = "https://" + domain
		}
		c.baseURL = domain
		res, err = c.loginOnce(ctx, account, password, authCode)
		if err != nil {
			return LoginResult{}, err
		}
	}

	switch res.Meta.Code {
	case 200:
		exp := time.Now().UTC().Add(24 * time.Hour)
		if res.LoginSession.ExpireTime > 0 {
			exp = time.Unix(res.LoginSession.ExpireTime, 0).UTC()
			if res.LoginSession.ExpireTime > 1e12 {
				exp = time.UnixMilli(res.LoginSession.ExpireTime).UTC()
			}
		}
		return LoginResult{
			SessionID:        res.LoginSession.SessionID,
			RefreshSessionID: res.LoginSession.RefreshSessionID,
			UserID:           res.LoginUser.UserID,
			BaseURL:          c.baseURL,
			ExpiresAt:        exp,
		}, nil
	case 1012, 60020, 60064:
		return LoginResult{}, ErrVerificationRequired
	default:
		return LoginResult{}, fmt.Errorf("hik-connect login failed (code %d): %s", res.Meta.Code, res.Meta.Message)
	}
}

func (c *Client) loginOnce(ctx context.Context, account, password, authCode string) (loginResponse, error) {
	sum := md5.Sum([]byte(password))
	passMD5 := hex.EncodeToString(sum[:])

	form := url.Values{}
	form.Set("account", account)
	form.Set("password", passMD5)
	form.Set("featureCode", "hik-client-desktop")
	if strings.TrimSpace(authCode) != "" {
		form.Set("authCode", strings.TrimSpace(authCode))
	}

	req, err := http.NewRequestWithContext(ctx, http.MethodPost, c.baseURL+"/v3/users/login/v2", strings.NewReader(form.Encode()))
	if err != nil {
		return loginResponse{}, err
	}
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	req.Header.Set("clientType", "55")

	resp, err := c.httpClient.Do(req)
	if err != nil {
		return loginResponse{}, fmt.Errorf("hik-connect login request: %w", err)
	}
	defer resp.Body.Close()

	raw, err := io.ReadAll(io.LimitReader(resp.Body, 2<<20))
	if err != nil {
		return loginResponse{}, fmt.Errorf("read login response: %w", err)
	}
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return loginResponse{}, fmt.Errorf("hik-connect login HTTP %d: %s", resp.StatusCode, strings.TrimSpace(string(raw)))
	}

	var parsed loginResponse
	if err := json.Unmarshal(raw, &parsed); err != nil {
		return loginResponse{}, fmt.Errorf("decode login json: %w", err)
	}
	return parsed, nil
}

type pageListResponse struct {
	Meta        apiMeta       `json:"meta"`
	DeviceInfos []CloudDevice `json:"deviceInfos"`
}

// ListDevices fetches devices bound to the Hik-Connect account.
func (c *Client) ListDevices(ctx context.Context, sessionID string) ([]CloudDevice, error) {
	if strings.TrimSpace(sessionID) == "" {
		return nil, ErrSessionExpired
	}

	req, err := http.NewRequestWithContext(ctx, http.MethodGet, c.baseURL+"/v3/userdevices/v1/resources/pagelist?groupId=-1&limit=100&offset=0", nil)
	if err != nil {
		return nil, err
	}
	req.Header.Set("sessionId", sessionID)
	req.Header.Set("clientType", "55")

	resp, err := c.httpClient.Do(req)
	if err != nil {
		return nil, fmt.Errorf("hik-connect list devices: %w", err)
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusUnauthorized {
		return nil, ErrSessionExpired
	}
	raw, err := io.ReadAll(io.LimitReader(resp.Body, 4<<20))
	if err != nil {
		return nil, fmt.Errorf("read devices response: %w", err)
	}
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return nil, fmt.Errorf("hik-connect pagelist HTTP %d: %s", resp.StatusCode, strings.TrimSpace(string(raw)))
	}

	var parsed pageListResponse
	if err := json.Unmarshal(raw, &parsed); err != nil {
		return nil, fmt.Errorf("decode pagelist json: %w", err)
	}
	if parsed.Meta.Code == 10002 || parsed.Meta.Code == 401 {
		return nil, ErrSessionExpired
	}
	if parsed.Meta.Code != 200 && parsed.Meta.Code != 0 {
		return nil, fmt.Errorf("hik-connect pagelist failed (code %d): %s", parsed.Meta.Code, parsed.Meta.Message)
	}
	return parsed.DeviceInfos, nil
}

// ResolveConnectTarget selects the best reachable host and ports (DDNS > External IP > Local IP).
func ResolveConnectTarget(cd CloudDevice) (host string, httpPort int, rtspPort int) {
	switch {
	case strings.TrimSpace(cd.DDNS.Domain) != "":
		host = strings.TrimSpace(cd.DDNS.Domain)
		httpPort = cd.DDNS.DDNSHTTPPort
		rtspPort = cd.DDNS.DDNSRTSPPort
	case strings.TrimSpace(cd.ExternalIP) != "":
		host = strings.TrimSpace(cd.ExternalIP)
		httpPort = cd.ExternalHTTPPort
		rtspPort = cd.ExternalRTSPPort
	default:
		host = strings.TrimSpace(cd.LocalIP)
		httpPort = cd.LocalHTTPPort
		rtspPort = cd.LocalRTSPPort
	}
	if httpPort <= 0 {
		httpPort = 80
	}
	if rtspPort <= 0 {
		rtspPort = 554
	}
	return host, httpPort, rtspPort
}

// MapDeviceType normalizes Hik-Connect deviceType values to local model types ("dvr", "nvr", "ipc").
func MapDeviceType(raw string) string {
	lower := strings.ToLower(strings.TrimSpace(raw))
	switch {
	case strings.Contains(lower, "nvr"):
		return "nvr"
	case strings.Contains(lower, "ipc") || strings.Contains(lower, "cam"):
		return "ipc"
	default:
		return "dvr"
	}
}

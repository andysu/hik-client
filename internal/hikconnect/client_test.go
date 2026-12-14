package hikconnect

import (
	"context"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"testing"
)

func TestHikConnectLoginRedirectAndDevices(t *testing.T) {
	var regionalSrv *httptest.Server
	regionalSrv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.Path {
		case "/v3/users/login/v2":
			_, _ = io.WriteString(w, `{
				"meta":{"code":200,"message":"OK"},
				"loginSession":{"sessionId":"sess-eu-123","refreshSessionId":"ref-1","expireTime":1900000000},
				"loginUser":{"userId":"u-42"}
			}`)
		case "/v3/userdevices/v1/resources/pagelist":
			if r.Header.Get("sessionId") != "sess-eu-123" {
				w.WriteHeader(http.StatusUnauthorized)
				return
			}
			_, _ = io.WriteString(w, `{
				"meta":{"code":200,"message":"OK"},
				"deviceInfos":[
					{
						"deviceSerial":"C12345678",
						"name":"Warehouse DVR",
						"deviceType":"DS-7216HUHI-K2",
						"status":1,
						"localIp":"192.168.1.64",
						"localHttpPort":80,
						"localRtspPort":554,
						"ddns":{"domain":"wh.dyndns.org","ddnsHttpPort":8088,"ddnsRtspPort":1554},
						"channelInfos":[
							{"channelNo":1,"channelName":"Gate","status":1},
							{"channelNo":2,"channelName":"Yard","status":0}
						]
					}
				]
			}`)
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	defer regionalSrv.Close()

	globalSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_, _ = io.WriteString(w, `{"meta":{"code":1015,"message":"redirect"},"loginArea":{"apiDomain":"`+regionalSrv.URL+`"}}`)
	}))
	defer globalSrv.Close()

	client := NewClient(globalSrv.URL)
	res, err := client.Login(context.Background(), "user@example.com", "secret", "")
	if err != nil {
		t.Fatalf("Login() error = %v", err)
	}
	if res.SessionID != "sess-eu-123" || res.BaseURL != regionalSrv.URL {
		t.Fatalf("unexpected login result: %+v", res)
	}

	devs, err := client.ListDevices(context.Background(), res.SessionID)
	if err != nil {
		t.Fatalf("ListDevices() error = %v", err)
	}
	if len(devs) != 1 || devs[0].DeviceSerial != "C12345678" || len(devs[0].ChannelInfos) != 2 {
		t.Fatalf("unexpected devices: %+v", devs)
	}

	host, httpPort, rtspPort := ResolveConnectTarget(devs[0])
	if host != "wh.dyndns.org" || httpPort != 8088 || rtspPort != 1554 {
		t.Fatalf("unexpected resolved target: %s %d %d", host, httpPort, rtspPort)
	}
}

func TestHikConnectVerificationRequired(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_, _ = io.WriteString(w, `{"meta":{"code":1012,"message":"need auth code"}}`)
	}))
	defer srv.Close()

	client := NewClient(srv.URL)
	_, err := client.Login(context.Background(), "user@example.com", "secret", "")
	if !errors.Is(err, ErrVerificationRequired) {
		t.Fatalf("expected ErrVerificationRequired, got %v", err)
	}
}

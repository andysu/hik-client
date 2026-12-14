package isapi

import (
	"crypto/md5"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"fmt"
	"hash"
	"io"
	"net/http"
	"strings"
)

type digestChallenge struct {
	Realm     string
	Nonce     string
	Qop       string
	Opaque    string
	Algorithm string
}

func parseDigestChallenge(header string) (digestChallenge, bool) {
	if !strings.HasPrefix(strings.ToLower(header), "digest ") {
		return digestChallenge{}, false
	}
	rest := strings.TrimSpace(header[len("digest "):])
	var ch digestChallenge
	for _, part := range splitAuthParams(rest) {
		kv := strings.SplitN(part, "=", 2)
		if len(kv) != 2 {
			continue
		}
		k := strings.ToLower(strings.TrimSpace(kv[0]))
		v := strings.Trim(strings.TrimSpace(kv[1]), `"`)
		switch k {
		case "realm":
			ch.Realm = v
		case "nonce":
			ch.Nonce = v
		case "qop":
			ch.Qop = v
		case "opaque":
			ch.Opaque = v
		case "algorithm":
			ch.Algorithm = v
		}
	}
	if ch.Realm == "" || ch.Nonce == "" {
		return digestChallenge{}, false
	}
	return ch, true
}

func splitAuthParams(s string) []string {
	var parts []string
	var cur strings.Builder
	inQuotes := false
	for i := 0; i < len(s); i++ {
		c := s[i]
		if c == '"' {
			inQuotes = !inQuotes
			cur.WriteByte(c)
			continue
		}
		if c == ',' && !inQuotes {
			parts = append(parts, cur.String())
			cur.Reset()
			continue
		}
		cur.WriteByte(c)
	}
	if cur.Len() > 0 {
		parts = append(parts, cur.String())
	}
	return parts
}

func buildDigestAuthHeader(method, uri, username, password string, ch digestChallenge, nc int) (string, error) {
	hashFn := func(data string) string {
		var h hash.Hash
		if strings.EqualFold(ch.Algorithm, "SHA-256") || strings.EqualFold(ch.Algorithm, "SHA-256-sess") {
			h = sha256.New()
		} else {
			h = md5.New()
		}
		_, _ = io.WriteString(h, data)
		return hex.EncodeToString(h.Sum(nil))
	}

	cnonceBytes := make([]byte, 8)
	if _, err := rand.Read(cnonceBytes); err != nil {
		return "", fmt.Errorf("generate cnonce: %w", err)
	}
	cnonce := hex.EncodeToString(cnonceBytes)

	ha1 := hashFn(fmt.Sprintf("%s:%s:%s", username, ch.Realm, password))
	if strings.HasSuffix(strings.ToLower(ch.Algorithm), "-sess") {
		ha1 = hashFn(fmt.Sprintf("%s:%s:%s", ha1, ch.Nonce, cnonce))
	}
	ha2 := hashFn(fmt.Sprintf("%s:%s", method, uri))

	qop := selectQop(ch.Qop)
	ncHex := fmt.Sprintf("%08x", nc)

	var response string
	if qop != "" {
		response = hashFn(fmt.Sprintf("%s:%s:%s:%s:%s:%s", ha1, ch.Nonce, ncHex, cnonce, qop, ha2))
	} else {
		response = hashFn(fmt.Sprintf("%s:%s:%s", ha1, ch.Nonce, ha2))
	}

	var b strings.Builder
	fmt.Fprintf(&b, `Digest username="%s", realm="%s", nonce="%s", uri="%s", response="%s"`,
		username, ch.Realm, ch.Nonce, uri, response)
	if ch.Algorithm != "" {
		fmt.Fprintf(&b, `, algorithm=%s`, ch.Algorithm)
	}
	if ch.Opaque != "" {
		fmt.Fprintf(&b, `, opaque="%s"`, ch.Opaque)
	}
	if qop != "" {
		fmt.Fprintf(&b, `, qop=%s, nc=%s, cnonce="%s"`, qop, ncHex, cnonce)
	}
	return b.String(), nil
}

func selectQop(raw string) string {
	if raw == "" {
		return ""
	}
	for _, item := range strings.Split(raw, ",") {
		if strings.TrimSpace(item) == "auth" {
			return "auth"
		}
	}
	return strings.TrimSpace(strings.Split(raw, ",")[0])
}

func buildBasicAuthHeader(username, password string) string {
	token := base64.StdEncoding.EncodeToString([]byte(username + ":" + password))
	return "Basic " + token
}

func isBasicChallenge(header string) bool {
	return strings.HasPrefix(strings.ToLower(strings.TrimSpace(header)), "basic")
}

func drainAndClose(resp *http.Response) {
	if resp != nil && resp.Body != nil {
		_, _ = io.Copy(io.Discard, io.LimitReader(resp.Body, 4096))
		_ = resp.Body.Close()
	}
}

package config

import "os"

// Config holds runtime settings for the backend server.
type Config struct {
	ListenAddr string
	DBPath     string
	StaticDir  string
}

// Load reads configuration from environment variables with sensible defaults.
func Load() Config {
	listenAddr := os.Getenv("HIK_LISTEN_ADDR")
	if listenAddr == "" {
		listenAddr = ":8080"
	}

	dbPath := os.Getenv("HIK_DB_PATH")
	if dbPath == "" {
		dbPath = "hik-client.db"
	}

	staticDir := os.Getenv("HIK_STATIC_DIR")
	if staticDir == "" {
		if info, err := os.Stat("frontend/dist"); err == nil && info.IsDir() {
			staticDir = "frontend/dist"
		}
	}

	return Config{
		ListenAddr: listenAddr,
		DBPath:     dbPath,
		StaticDir:  staticDir,
	}
}

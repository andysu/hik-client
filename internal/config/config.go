package config

import "os"

// Config holds runtime settings for the backend server.
type Config struct {
	ListenAddr string
	DBPath     string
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

	return Config{
		ListenAddr: listenAddr,
		DBPath:     dbPath,
	}
}

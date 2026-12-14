package main

import (
	"context"
	"errors"
	"log"
	"net/http"
	"os/signal"
	"syscall"
	"time"

	"github.com/andysu/hik-client/internal/api"
	"github.com/andysu/hik-client/internal/config"
	"github.com/andysu/hik-client/internal/media"
	"github.com/andysu/hik-client/internal/store"
)

func main() {
	cfg := config.Load()

	st, err := store.Open(cfg.DBPath)
	if err != nil {
		log.Fatalf("open store: %v", err)
	}
	defer st.Close()

	if err := st.Migrate(context.Background()); err != nil {
		log.Fatalf("migrate store: %v", err)
	}

	mediaMgr, err := media.NewManager()
	if err != nil {
		log.Fatalf("init media manager: %v", err)
	}
	defer mediaMgr.Close()

	apiSrv := api.NewServer(st, mediaMgr)
	if cfg.StaticDir != "" {
		apiSrv.MountStatic(cfg.StaticDir)
	}
	httpSrv := &http.Server{
		Addr:              cfg.ListenAddr,
		Handler:           apiSrv.Handler(),
		ReadHeaderTimeout: 10 * time.Second,
	}

	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer stop()

	go func() {
		log.Printf("hik-client server listening on %s (db=%s)", cfg.ListenAddr, cfg.DBPath)
		if err := httpSrv.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
			log.Fatalf("http server: %v", err)
		}
	}()

	<-ctx.Done()
	shutdownCtx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	if err := httpSrv.Shutdown(shutdownCtx); err != nil {
		log.Printf("graceful shutdown error: %v", err)
	}
}

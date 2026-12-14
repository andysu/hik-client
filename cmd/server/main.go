package main

import (
	"context"
	"errors"
	"flag"
	"log"
	"net"
	"net/http"
	"os/exec"
	"os/signal"
	"runtime"
	"strings"
	"syscall"
	"time"

	"github.com/andysu/hik-client/internal/api"
	"github.com/andysu/hik-client/internal/config"
	"github.com/andysu/hik-client/internal/media"
	"github.com/andysu/hik-client/internal/store"
	"github.com/andysu/hik-client/internal/webui"
)

func main() {
	cfg := config.Load()

	listenFlag := flag.String("listen", cfg.ListenAddr, "HTTP listen address")
	dbFlag := flag.String("db", cfg.DBPath, "SQLite database path")
	openBrowser := flag.Bool("open", false, "Open Web UI in default browser on startup")
	flag.Parse()

	cfg.ListenAddr = *listenFlag
	cfg.DBPath = *dbFlag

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
	} else if embedded := webui.DistFS(); embedded != nil {
		apiSrv.MountFS(embedded)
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
		if *openBrowser {
			go launchBrowser(browserURL(cfg.ListenAddr))
		}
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

func browserURL(addr string) string {
	host, port, err := net.SplitHostPort(addr)
	if err != nil {
		return "http://127.0.0.1:8080"
	}
	if host == "" || host == "0.0.0.0" || host == "::" {
		host = "127.0.0.1"
	}
	return "http://" + net.JoinHostPort(host, port)
}

func launchBrowser(url string) {
	time.Sleep(350 * time.Millisecond)
	var cmd *exec.Cmd
	switch runtime.GOOS {
	case "linux":
		cmd = exec.Command("xdg-open", url)
	case "darwin":
		cmd = exec.Command("open", url)
	case "windows":
		cmd = exec.Command("rundll32", "url.dll,FileProtocolHandler", url)
	default:
		return
	}
	if !strings.HasPrefix(url, "http://") && !strings.HasPrefix(url, "https://") {
		return
	}
	_ = cmd.Start()
}

package store

import (
	"context"
	"errors"
	"path/filepath"
	"testing"
	"time"

	"github.com/andysu/hik-client/internal/model"
)

func openTestStore(t *testing.T) *Store {
	t.Helper()
	dbPath := filepath.Join(t.TempDir(), "test.db")
	s, err := Open(dbPath)
	if err != nil {
		t.Fatalf("Open() error = %v", err)
	}
	t.Cleanup(func() {
		_ = s.Close()
	})
	if err := s.Migrate(context.Background()); err != nil {
		t.Fatalf("Migrate() error = %v", err)
	}
	return s
}

func TestMigrateIdempotent(t *testing.T) {
	s := openTestStore(t)
	if err := s.Migrate(context.Background()); err != nil {
		t.Fatalf("second Migrate() error = %v", err)
	}
}

func TestDeviceCRUDAndChannels(t *testing.T) {
	s := openTestStore(t)
	ctx := context.Background()

	in := model.DeviceInput{
		Name:       "Office DVR",
		Host:       "192.168.1.64",
		HTTPPort:   80,
		RTSPPort:   554,
		Username:   "admin",
		Password:   "secret123",
		DeviceType: "dvr",
	}

	created, err := s.CreateDevice(ctx, in)
	if err != nil {
		t.Fatalf("CreateDevice() error = %v", err)
	}
	if created.ID == 0 || created.Name != "Office DVR" || created.Password != "secret123" {
		t.Fatalf("unexpected created device: %+v", created)
	}

	list, err := s.ListDevices(ctx)
	if err != nil {
		t.Fatalf("ListDevices() error = %v", err)
	}
	if len(list) != 1 {
		t.Fatalf("expected 1 device, got %d", len(list))
	}

	// Update without password should preserve existing password.
	upd := model.DeviceInput{
		Name:       "Office DVR Updated",
		Host:       "192.168.1.65",
		HTTPPort:   8081,
		RTSPPort:   554,
		Username:   "admin",
		Password:   "",
		UseHTTPS:   true,
		DeviceType: "nvr",
	}
	updated, err := s.UpdateDevice(ctx, created.ID, upd)
	if err != nil {
		t.Fatalf("UpdateDevice() error = %v", err)
	}
	if updated.Name != "Office DVR Updated" || updated.Password != "secret123" || !updated.UseHTTPS {
		t.Fatalf("unexpected updated device: %+v", updated)
	}

	channels := []model.Channel{
		{ChannelNo: 1, Name: "Entrance", Enabled: true, MainStreamID: 101, SubStreamID: 102, HasPTZ: false},
		{ChannelNo: 2, Name: "Gate", Enabled: true, MainStreamID: 201, SubStreamID: 202, HasPTZ: true},
	}
	if err := s.ReplaceChannels(ctx, created.ID, channels); err != nil {
		t.Fatalf("ReplaceChannels() error = %v", err)
	}
	gotChannels, err := s.ListChannels(ctx, created.ID)
	if err != nil {
		t.Fatalf("ListChannels() error = %v", err)
	}
	if len(gotChannels) != 2 || !gotChannels[1].HasPTZ {
		t.Fatalf("unexpected channels: %+v", gotChannels)
	}

	if err := s.DeleteDevice(ctx, created.ID); err != nil {
		t.Fatalf("DeleteDevice() error = %v", err)
	}
	if _, err := s.GetDevice(ctx, created.ID); !errors.Is(err, ErrNotFound) {
		t.Fatalf("expected ErrNotFound after delete, got %v", err)
	}
}

func TestCloudAccountAndUpsertCloudDevice(t *testing.T) {
	s := openTestStore(t)
	ctx := context.Background()

	acc, err := s.UpsertCloudAccount(ctx, model.CloudAccount{
		Provider:  "hikconnect",
		Account:   "test@example.com",
		BaseURL:   "https://apiieu.hik-connect.com",
		SessionID: "sess-1",
		ExpiresAt: time.Now().Add(time.Hour),
	})
	if err != nil {
		t.Fatalf("UpsertCloudAccount() error = %v", err)
	}
	if acc.ID == 0 || acc.Account != "test@example.com" {
		t.Fatalf("unexpected account: %+v", acc)
	}

	dev, err := s.UpsertCloudDevice(ctx, model.DeviceInput{
		Name:           "Cloud DVR",
		Host:           "cloud.dyndns.org",
		HTTPPort:       8080,
		RTSPPort:       554,
		Username:       "admin",
		Password:       "dvr-pass",
		DeviceType:     "dvr",
		Source:         "hikconnect",
		SerialNo:       "SN12345",
		CloudAccountID: acc.ID,
	})
	if err != nil {
		t.Fatalf("UpsertCloudDevice() create error = %v", err)
	}
	if dev.Source != "hikconnect" || dev.SerialNo != "SN12345" {
		t.Fatalf("unexpected cloud device: %+v", dev)
	}

	// Re-sync with empty password should preserve existing password
	updated, err := s.UpsertCloudDevice(ctx, model.DeviceInput{
		Name:           "Cloud DVR Renamed",
		Host:           "cloud2.dyndns.org",
		HTTPPort:       8080,
		RTSPPort:       1554,
		Username:       "admin",
		DeviceType:     "dvr",
		Source:         "hikconnect",
		SerialNo:       "SN12345",
		CloudAccountID: acc.ID,
	})
	if err != nil {
		t.Fatalf("UpsertCloudDevice() update error = %v", err)
	}
	if updated.ID != dev.ID || updated.Password != "dvr-pass" || updated.Host != "cloud2.dyndns.org" {
		t.Fatalf("unexpected updated cloud device: %+v", updated)
	}

	if err := s.DeleteCloudAccount(ctx, acc.ID); err != nil {
		t.Fatalf("DeleteCloudAccount() error = %v", err)
	}
}

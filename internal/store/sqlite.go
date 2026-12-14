package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"time"

	"github.com/andysu/hik-client/internal/model"
	_ "modernc.org/sqlite"
)

// ErrNotFound is returned when a requested record does not exist.
var ErrNotFound = errors.New("record not found")

// Store wraps SQLite persistence for devices and channels.
type Store struct {
	db *sql.DB
}

// Open opens a SQLite database at dbPath and configures pragmas.
func Open(dbPath string) (*Store, error) {
	db, err := sql.Open("sqlite", dbPath)
	if err != nil {
		return nil, fmt.Errorf("open sqlite: %w", err)
	}

	if _, err := db.Exec(`PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL;`); err != nil {
		_ = db.Close()
		return nil, fmt.Errorf("configure sqlite pragmas: %w", err)
	}

	return &Store{db: db}, nil
}

// Close closes the underlying database connection.
func (s *Store) Close() error {
	return s.db.Close()
}

// Migrate creates or updates the database schema idempotently.
func (s *Store) Migrate(ctx context.Context) error {
	const schema = `
CREATE TABLE IF NOT EXISTS devices (
	id INTEGER PRIMARY KEY AUTOINCREMENT,
	name TEXT NOT NULL,
	host TEXT NOT NULL,
	http_port INTEGER NOT NULL DEFAULT 80,
	rtsp_port INTEGER NOT NULL DEFAULT 554,
	username TEXT NOT NULL,
	password TEXT NOT NULL,
	use_https INTEGER NOT NULL DEFAULT 0,
	device_type TEXT NOT NULL DEFAULT 'dvr',
	created_at DATETIME NOT NULL,
	updated_at DATETIME NOT NULL
);

CREATE TABLE IF NOT EXISTS channels (
	id INTEGER PRIMARY KEY AUTOINCREMENT,
	device_id INTEGER NOT NULL,
	channel_no INTEGER NOT NULL,
	name TEXT NOT NULL,
	enabled INTEGER NOT NULL DEFAULT 1,
	main_stream_id INTEGER NOT NULL,
	sub_stream_id INTEGER NOT NULL,
	has_ptz INTEGER NOT NULL DEFAULT 0,
	UNIQUE(device_id, channel_no),
	FOREIGN KEY(device_id) REFERENCES devices(id) ON DELETE CASCADE
);`

	if _, err := s.db.ExecContext(ctx, schema); err != nil {
		return fmt.Errorf("run migrations: %w", err)
	}
	return nil
}

// ListDevices returns all devices ordered by ID.
func (s *Store) ListDevices(ctx context.Context) ([]model.Device, error) {
	rows, err := s.db.QueryContext(ctx, `
		SELECT id, name, host, http_port, rtsp_port, username, password, use_https, device_type, created_at, updated_at
		FROM devices
		ORDER BY id ASC`)
	if err != nil {
		return nil, fmt.Errorf("list devices: %w", err)
	}
	defer rows.Close()

	devices := make([]model.Device, 0)
	for rows.Next() {
		d, err := scanDevice(rows)
		if err != nil {
			return nil, fmt.Errorf("scan device: %w", err)
		}
		devices = append(devices, d)
	}
	if err := rows.Err(); err != nil {
		return nil, fmt.Errorf("iterate devices: %w", err)
	}
	return devices, nil
}

// GetDevice returns a single device by ID.
func (s *Store) GetDevice(ctx context.Context, id int64) (model.Device, error) {
	row := s.db.QueryRowContext(ctx, `
		SELECT id, name, host, http_port, rtsp_port, username, password, use_https, device_type, created_at, updated_at
		FROM devices
		WHERE id = ?`, id)

	d, err := scanDevice(row)
	if errors.Is(err, sql.ErrNoRows) {
		return model.Device{}, ErrNotFound
	}
	if err != nil {
		return model.Device{}, fmt.Errorf("get device %d: %w", id, err)
	}
	return d, nil
}

// CreateDevice inserts a new device record and returns the created entity.
func (s *Store) CreateDevice(ctx context.Context, in model.DeviceInput) (model.Device, error) {
	now := time.Now().UTC()
	res, err := s.db.ExecContext(ctx, `
		INSERT INTO devices (name, host, http_port, rtsp_port, username, password, use_https, device_type, created_at, updated_at)
		VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
		in.Name, in.Host, in.HTTPPort, in.RTSPPort, in.Username, in.Password, boolToInt(in.UseHTTPS), in.DeviceType, now, now,
	)
	if err != nil {
		return model.Device{}, fmt.Errorf("insert device: %w", err)
	}
	id, err := res.LastInsertId()
	if err != nil {
		return model.Device{}, fmt.Errorf("last insert id: %w", err)
	}
	return s.GetDevice(ctx, id)
}

// UpdateDevice updates an existing device. If in.Password is empty, the existing password is kept.
func (s *Store) UpdateDevice(ctx context.Context, id int64, in model.DeviceInput) (model.Device, error) {
	existing, err := s.GetDevice(ctx, id)
	if err != nil {
		return model.Device{}, err
	}

	password := in.Password
	if password == "" {
		password = existing.Password
	}

	now := time.Now().UTC()
	_, err = s.db.ExecContext(ctx, `
		UPDATE devices
		SET name = ?, host = ?, http_port = ?, rtsp_port = ?, username = ?, password = ?, use_https = ?, device_type = ?, updated_at = ?
		WHERE id = ?`,
		in.Name, in.Host, in.HTTPPort, in.RTSPPort, in.Username, password, boolToInt(in.UseHTTPS), in.DeviceType, now, id,
	)
	if err != nil {
		return model.Device{}, fmt.Errorf("update device %d: %w", id, err)
	}
	return s.GetDevice(ctx, id)
}

// DeleteDevice removes a device and its channels (via ON DELETE CASCADE).
func (s *Store) DeleteDevice(ctx context.Context, id int64) error {
	res, err := s.db.ExecContext(ctx, `DELETE FROM devices WHERE id = ?`, id)
	if err != nil {
		return fmt.Errorf("delete device %d: %w", id, err)
	}
	n, err := res.RowsAffected()
	if err != nil {
		return fmt.Errorf("rows affected: %w", err)
	}
	if n == 0 {
		return ErrNotFound
	}
	return nil
}

// ListChannels returns all channels for the specified device ordered by channel_no.
func (s *Store) ListChannels(ctx context.Context, deviceID int64) ([]model.Channel, error) {
	if _, err := s.GetDevice(ctx, deviceID); err != nil {
		return nil, err
	}

	rows, err := s.db.QueryContext(ctx, `
		SELECT id, device_id, channel_no, name, enabled, main_stream_id, sub_stream_id, has_ptz
		FROM channels
		WHERE device_id = ?
		ORDER BY channel_no ASC`, deviceID)
	if err != nil {
		return nil, fmt.Errorf("list channels: %w", err)
	}
	defer rows.Close()

	channels := make([]model.Channel, 0)
	for rows.Next() {
		var ch model.Channel
		var enabledInt, ptzInt int
		if err := rows.Scan(&ch.ID, &ch.DeviceID, &ch.ChannelNo, &ch.Name, &enabledInt, &ch.MainStreamID, &ch.SubStreamID, &ptzInt); err != nil {
			return nil, fmt.Errorf("scan channel: %w", err)
		}
		ch.Enabled = enabledInt != 0
		ch.HasPTZ = ptzInt != 0
		channels = append(channels, ch)
	}
	if err := rows.Err(); err != nil {
		return nil, fmt.Errorf("iterate channels: %w", err)
	}
	return channels, nil
}

// ReplaceChannels replaces all channels for a device inside a transaction.
func (s *Store) ReplaceChannels(ctx context.Context, deviceID int64, channels []model.Channel) error {
	if _, err := s.GetDevice(ctx, deviceID); err != nil {
		return err
	}

	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return fmt.Errorf("begin tx: %w", err)
	}
	defer tx.Rollback()

	if _, err := tx.ExecContext(ctx, `DELETE FROM channels WHERE device_id = ?`, deviceID); err != nil {
		return fmt.Errorf("clear channels: %w", err)
	}

	stmt, err := tx.PrepareContext(ctx, `
		INSERT INTO channels (device_id, channel_no, name, enabled, main_stream_id, sub_stream_id, has_ptz)
		VALUES (?, ?, ?, ?, ?, ?, ?)`)
	if err != nil {
		return fmt.Errorf("prepare insert channel: %w", err)
	}
	defer stmt.Close()

	for _, ch := range channels {
		if _, err := stmt.ExecContext(ctx, deviceID, ch.ChannelNo, ch.Name, boolToInt(ch.Enabled), ch.MainStreamID, ch.SubStreamID, boolToInt(ch.HasPTZ)); err != nil {
			return fmt.Errorf("insert channel %d: %w", ch.ChannelNo, err)
		}
	}

	if err := tx.Commit(); err != nil {
		return fmt.Errorf("commit channels: %w", err)
	}
	return nil
}

type rowScanner interface {
	Scan(dest ...any) error
}

func scanDevice(s rowScanner) (model.Device, error) {
	var d model.Device
	var useHTTPSInt int
	err := s.Scan(
		&d.ID,
		&d.Name,
		&d.Host,
		&d.HTTPPort,
		&d.RTSPPort,
		&d.Username,
		&d.Password,
		&useHTTPSInt,
		&d.DeviceType,
		&d.CreatedAt,
		&d.UpdatedAt,
	)
	if err != nil {
		return model.Device{}, err
	}
	d.UseHTTPS = useHTTPSInt != 0
	return d, nil
}

func boolToInt(v bool) int {
	if v {
		return 1
	}
	return 0
}

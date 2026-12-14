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
);

CREATE TABLE IF NOT EXISTS cloud_accounts (
	id INTEGER PRIMARY KEY AUTOINCREMENT,
	provider TEXT NOT NULL DEFAULT 'hikconnect',
	account TEXT NOT NULL,
	base_url TEXT NOT NULL,
	session_id TEXT NOT NULL,
	refresh_session_id TEXT NOT NULL DEFAULT '',
	user_id TEXT NOT NULL DEFAULT '',
	expires_at DATETIME NOT NULL,
	created_at DATETIME NOT NULL,
	updated_at DATETIME NOT NULL,
	UNIQUE(provider, account)
);`

	if _, err := s.db.ExecContext(ctx, schema); err != nil {
		return fmt.Errorf("run migrations: %w", err)
	}

	if err := s.ensureDeviceColumn(ctx, "source", "TEXT NOT NULL DEFAULT 'local'"); err != nil {
		return err
	}
	if err := s.ensureDeviceColumn(ctx, "serial_no", "TEXT NOT NULL DEFAULT ''"); err != nil {
		return err
	}
	if err := s.ensureDeviceColumn(ctx, "cloud_account_id", "INTEGER NOT NULL DEFAULT 0"); err != nil {
		return err
	}
	return nil
}

func (s *Store) ensureDeviceColumn(ctx context.Context, column, definition string) error {
	rows, err := s.db.QueryContext(ctx, `PRAGMA table_info(devices)`)
	if err != nil {
		return fmt.Errorf("inspect devices schema: %w", err)
	}
	defer rows.Close()

	for rows.Next() {
		var cid int
		var name, colType string
		var notNull, pk int
		var dflt sql.NullString
		if err := rows.Scan(&cid, &name, &colType, &notNull, &dflt, &pk); err != nil {
			return fmt.Errorf("scan table_info: %w", err)
		}
		if name == column {
			return nil
		}
	}
	if err := rows.Err(); err != nil {
		return fmt.Errorf("iterate table_info: %w", err)
	}

	if _, err := s.db.ExecContext(ctx, fmt.Sprintf(`ALTER TABLE devices ADD COLUMN %s %s`, column, definition)); err != nil {
		return fmt.Errorf("add column %s: %w", column, err)
	}
	return nil
}

// ListDevices returns all devices ordered by ID.
func (s *Store) ListDevices(ctx context.Context) ([]model.Device, error) {
	rows, err := s.db.QueryContext(ctx, `
		SELECT id, name, host, http_port, rtsp_port, username, password, use_https, device_type, source, serial_no, cloud_account_id, created_at, updated_at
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
		SELECT id, name, host, http_port, rtsp_port, username, password, use_https, device_type, source, serial_no, cloud_account_id, created_at, updated_at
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
	source := in.Source
	if source == "" {
		source = "local"
	}
	now := time.Now().UTC()
	res, err := s.db.ExecContext(ctx, `
		INSERT INTO devices (name, host, http_port, rtsp_port, username, password, use_https, device_type, source, serial_no, cloud_account_id, created_at, updated_at)
		VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
		in.Name, in.Host, in.HTTPPort, in.RTSPPort, in.Username, in.Password, boolToInt(in.UseHTTPS), in.DeviceType, source, in.SerialNo, in.CloudAccountID, now, now,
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
	source := in.Source
	if source == "" {
		source = existing.Source
	}
	serialNo := in.SerialNo
	if serialNo == "" {
		serialNo = existing.SerialNo
	}
	cloudAccountID := in.CloudAccountID
	if cloudAccountID == 0 {
		cloudAccountID = existing.CloudAccountID
	}

	now := time.Now().UTC()
	_, err = s.db.ExecContext(ctx, `
		UPDATE devices
		SET name = ?, host = ?, http_port = ?, rtsp_port = ?, username = ?, password = ?, use_https = ?, device_type = ?, source = ?, serial_no = ?, cloud_account_id = ?, updated_at = ?
		WHERE id = ?`,
		in.Name, in.Host, in.HTTPPort, in.RTSPPort, in.Username, password, boolToInt(in.UseHTTPS), in.DeviceType, source, serialNo, cloudAccountID, now, id,
	)
	if err != nil {
		return model.Device{}, fmt.Errorf("update device %d: %w", id, err)
	}
	return s.GetDevice(ctx, id)
}

// UpsertCloudDevice creates or updates a device imported from a cloud account by (cloud_account_id, serial_no).
func (s *Store) UpsertCloudDevice(ctx context.Context, in model.DeviceInput) (model.Device, error) {
	var existingID int64
	err := s.db.QueryRowContext(ctx, `
		SELECT id FROM devices WHERE cloud_account_id = ? AND serial_no = ? LIMIT 1`,
		in.CloudAccountID, in.SerialNo,
	).Scan(&existingID)
	if errors.Is(err, sql.ErrNoRows) {
		return s.CreateDevice(ctx, in)
	}
	if err != nil {
		return model.Device{}, fmt.Errorf("find cloud device: %w", err)
	}

	existing, err := s.GetDevice(ctx, existingID)
	if err != nil {
		return model.Device{}, err
	}
	// Preserve user-configured local RTSP/ISAPI credentials if already customized.
	if existing.Username != "" && existing.Username != "admin" {
		in.Username = existing.Username
	}
	if existing.Password != "" && in.Password == "" {
		in.Password = existing.Password
	}
	return s.UpdateDevice(ctx, existingID, in)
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

// ListCloudAccounts returns all stored cloud accounts ordered by ID.
func (s *Store) ListCloudAccounts(ctx context.Context) ([]model.CloudAccount, error) {
	rows, err := s.db.QueryContext(ctx, `
		SELECT id, provider, account, base_url, session_id, refresh_session_id, user_id, expires_at, created_at, updated_at
		FROM cloud_accounts
		ORDER BY id ASC`)
	if err != nil {
		return nil, fmt.Errorf("list cloud accounts: %w", err)
	}
	defer rows.Close()

	accounts := make([]model.CloudAccount, 0)
	for rows.Next() {
		a, err := scanCloudAccount(rows)
		if err != nil {
			return nil, fmt.Errorf("scan cloud account: %w", err)
		}
		accounts = append(accounts, a)
	}
	if err := rows.Err(); err != nil {
		return nil, fmt.Errorf("iterate cloud accounts: %w", err)
	}
	return accounts, nil
}

// GetCloudAccount returns a single cloud account by ID.
func (s *Store) GetCloudAccount(ctx context.Context, id int64) (model.CloudAccount, error) {
	row := s.db.QueryRowContext(ctx, `
		SELECT id, provider, account, base_url, session_id, refresh_session_id, user_id, expires_at, created_at, updated_at
		FROM cloud_accounts
		WHERE id = ?`, id)
	a, err := scanCloudAccount(row)
	if errors.Is(err, sql.ErrNoRows) {
		return model.CloudAccount{}, ErrNotFound
	}
	if err != nil {
		return model.CloudAccount{}, fmt.Errorf("get cloud account %d: %w", id, err)
	}
	return a, nil
}

// UpsertCloudAccount creates or updates a cloud account session by (provider, account).
func (s *Store) UpsertCloudAccount(ctx context.Context, acc model.CloudAccount) (model.CloudAccount, error) {
	now := time.Now().UTC()
	if acc.Provider == "" {
		acc.Provider = "hikconnect"
	}
	_, err := s.db.ExecContext(ctx, `
		INSERT INTO cloud_accounts (provider, account, base_url, session_id, refresh_session_id, user_id, expires_at, created_at, updated_at)
		VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
		ON CONFLICT(provider, account) DO UPDATE SET
			base_url = excluded.base_url,
			session_id = excluded.session_id,
			refresh_session_id = excluded.refresh_session_id,
			user_id = excluded.user_id,
			expires_at = excluded.expires_at,
			updated_at = excluded.updated_at`,
		acc.Provider, acc.Account, acc.BaseURL, acc.SessionID, acc.RefreshSessionID, acc.UserID, acc.ExpiresAt.UTC(), now, now,
	)
	if err != nil {
		return model.CloudAccount{}, fmt.Errorf("upsert cloud account: %w", err)
	}
	var id int64
	if err := s.db.QueryRowContext(ctx, `SELECT id FROM cloud_accounts WHERE provider = ? AND account = ?`, acc.Provider, acc.Account).Scan(&id); err != nil {
		return model.CloudAccount{}, fmt.Errorf("query cloud account id: %w", err)
	}
	return s.GetCloudAccount(ctx, id)
}

// DeleteCloudAccount removes a cloud account.
func (s *Store) DeleteCloudAccount(ctx context.Context, id int64) error {
	res, err := s.db.ExecContext(ctx, `DELETE FROM cloud_accounts WHERE id = ?`, id)
	if err != nil {
		return fmt.Errorf("delete cloud account %d: %w", id, err)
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
		&d.Source,
		&d.SerialNo,
		&d.CloudAccountID,
		&d.CreatedAt,
		&d.UpdatedAt,
	)
	if err != nil {
		return model.Device{}, err
	}
	d.UseHTTPS = useHTTPSInt != 0
	return d, nil
}

func scanCloudAccount(s rowScanner) (model.CloudAccount, error) {
	var a model.CloudAccount
	err := s.Scan(
		&a.ID,
		&a.Provider,
		&a.Account,
		&a.BaseURL,
		&a.SessionID,
		&a.RefreshSessionID,
		&a.UserID,
		&a.ExpiresAt,
		&a.CreatedAt,
		&a.UpdatedAt,
	)
	if err != nil {
		return model.CloudAccount{}, err
	}
	return a, nil
}

func boolToInt(v bool) int {
	if v {
		return 1
	}
	return 0
}

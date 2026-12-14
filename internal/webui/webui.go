//go:build !embed_ui

package webui

import "io/fs"

// DistFS returns nil when built without the embed_ui tag.
func DistFS() fs.FS {
	return nil
}

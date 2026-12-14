//go:build embed_ui

package webui

import (
	"io/fs"

	"github.com/andysu/hik-client/frontend"
)

// DistFS returns the embedded frontend/dist filesystem.
func DistFS() fs.FS {
	sub, err := fs.Sub(frontend.DistFS, "dist")
	if err != nil {
		return nil
	}
	return sub
}

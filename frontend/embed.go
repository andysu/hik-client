//go:build embed_ui

package frontend

import "embed"

// DistFS contains the built Svelte frontend assets.
//
//go:embed all:dist
var DistFS embed.FS

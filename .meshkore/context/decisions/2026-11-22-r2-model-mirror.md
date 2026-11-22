---
title: Model mirror in our Cloudflare R2
updated: 2026-11-22
---

# Model mirror in our Cloudflare R2

- Status: accepted.
- R2 bucket `meshkore-data`, served at `data.meshkore.com` and at a public
  `r2.dev` URL for networks that block meshkore.com.
- Nodes download in catalog order: data.meshkore.com, then r2.dev, then
  upstream. Each download is checked for size and sha256.
- Only the model in use is mirrored. The cost is under 1 USD a month.
- Desktop installers are served from the same bucket, under `downloads/`.

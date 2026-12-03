---
title: Model mirror in our Cloudflare R2
updated: 2026-11-23
---

# Model mirror in our Cloudflare R2

- Status: accepted.
- R2 bucket `meshkore-data`, served at `data.meshkore.com` and at a public
  `r2.dev` URL for networks that block meshkore.com.
- Nodes download in this order: data.meshkore.com, then r2.dev, then
  upstream. Each download is checked for size and sha256.
- Every model the cluster can use is mirrored (since 2026-11-23; this
  replaced "only the model in use"): each model in the catalog or ladder,
  not only the one serving now. A model that leaves the ladder leaves the
  bucket. A catalog entry ships only once its file is in the bucket with
  matching size and sha256.
- The node enforces the order itself, whatever the catalog lists, and logs
  which source served the file. The app's package step refuses to build a
  catalog whose first source is not data.meshkore.com.
- Desktop installers are served from the same bucket, under `downloads/`.

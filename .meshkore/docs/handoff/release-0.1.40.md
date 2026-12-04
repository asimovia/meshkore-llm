# Release 0.1.40: engine b12977 + Qwen4-35B-A3B (run on the head-capable Mac)

Code is on main (POOL76, POOL15). These steps need the Mac: Apple
signing and notarization, the master Cloudflare token (R2) and Fly auth.
Follow W1; this page only adds what is specific to 0.1.40. The order is
mandatory.

## 1. Mirror Qwen4 to R2 (before any build)

`package-macos.sh` refuses a catalog file the mirror does not serve, and a
node runs only models in its own compiled catalog. So Qwen4 goes to R2
first, then into `catalog.toml`, then into the build.

R2 S3 keys come from the master token (CATALOG.md, "R2 meshkore-data"):
Access Key ID = the token's id (`/user/tokens/verify`), Secret = sha256 of
the token value. Stream from Hugging Face straight to R2 (no local copy):

```bash
export RCLONE_CONFIG_R2_TYPE=s3 RCLONE_CONFIG_R2_PROVIDER=Cloudflare \
  RCLONE_CONFIG_R2_ENDPOINT=https://875bd2c5943a18d6c520d894ed12905f.r2.cloudflarestorage.com \
  RCLONE_CONFIG_R2_ACCESS_KEY_ID=<token id> RCLONE_CONFIG_R2_SECRET_ACCESS_KEY=<sha256 of token>
R=139730111990ae9f6dee8c4660d15a3b7a127c95   # ggml-org/Qwen4-35B-A3B-GGUF revision checked 2026-12-04
for f in Q8_0:qwen4-35b-a3b-q8_0.gguf Q6_K:qwen4-35b-a3b-q6_k.gguf; do
  q=${f%%:*}; o=${f#*:}
  rclone copyurl "https://huggingface.co/ggml-org/Qwen4-35B-A3B-GGUF/resolve/$R/Qwen4-35B-A3B-$q.gguf" "r2:meshkore-data/models/$o"
done
# Read back through the public domain and compare with catalog-pending.toml:
curl -sL https://data.meshkore.com/models/qwen4-35b-a3b-q8_0.gguf | shasum -a 256   # 346e6363…23b0
curl -sL https://data.meshkore.com/models/qwen4-35b-a3b-q6_k.gguf | shasum -a 256   # 6c23a97a…3888
```

Optional, for the MTP bake-off: `mtp-Qwen4-35B-A3B-Q8_0.gguf` (2,018,664,448
bytes, sha256 `2e991bee…4f9c`) to the head as
`<models dir>/qwen4-35b-a3b-q8.mtp.gguf`. Not in the catalog.

## 2. Move the entries and test

Move the two `qwen4-35b-a3b-*` blocks (with their comment) from
`shared/pool/catalog-pending.toml` to `shared/pool/catalog.toml`, then:

```bash
cargo test -q -p hyverk-pool -p hyverk-pool-hub -p hyverk-node
```

`catalog::tests::qwen4_rungs_need_a_new_engine` and the placement test
read the pending file; point them at `Catalog::builtin()` in the same
commit. Commit and push (W1 §2e privacy check first).

## 3. Hub first

W1 §3 from a clean `llm` origin/main. With every node still on b12606
nothing changes: they all fall in the legacy build group. Check
`/pool/v1/status` is `serving` and Try answers. **No 0.1.40 node before
this hub is live**: an older hub would put a b12977 node in a copy with
b12606 nodes, and that copy never loads (`RPC server version mismatch`).

## 4. Build 0.1.40 (W1 §2, §2b)

- macOS: `scripts/package-macos.sh` and `scripts/package-node.sh` build the
  patched engine from `meshkore-b12977.patch` (`build-llama-macos.sh`) and
  sign and notarize as usual.
- Windows: the CI `desktop` artifact `hyverk-windows` plus
  `scripts/release-windows-update.sh`; headless from CI `node-packages`.
- Linux: CI `node-packages`.
- `scripts/release-node.sh` (every platform; release key
  `../.meshkore/credentials/node-release.key`).

## 5. Canary, then everyone (W1 §2a)

1. Canary: the worker PC. It is outside the serving copy, so the Macs keep
   serving on b12606. Its admin row must say `Engine: llama.cpp b12977`.
2. Upload the manifests last, with `HYVERK_UPDATE_GAP_OK=1` (already set):
   when the first Mac updates there is one reload gap; the copy re-forms on
   b12977 once both Macs are on 0.1.40.
3. Qwen4 rung: the pool steps down to the strongest model that fits only
   when the pinned one does not. To serve Qwen4 now, pin
   `HYVERK_POOL_MODEL=qwen4-35b-a3b-q8` in `agents/infra/agents-host/tenants.json`
   and redeploy the hub. Make-before-break keeps the current copy until
   every member holds its Qwen4 share on disk. Keep the 125B pin if the
   125B serves; Qwen4 Q8_0 is then the fallback (rank 32 > Qwen3.6's 30).

## 6. Checks and record

- Service, not versions: `serving`, Try answers, a request through a node.
- Each node's admin row shows b12977.
- Measurements for the decision record: b12606 vs b12977 tok/s on the same
  model; Qwen4 Q8_0 with and without MTP.
- Diary entry (W1 §5), POOL15 and POOL76 closed when these pass.

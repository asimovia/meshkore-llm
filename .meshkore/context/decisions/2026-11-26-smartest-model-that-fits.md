---
title: The pool serves the smartest model that fits, with slack
updated: 2026-11-27
---

# The pool serves the smartest model that fits, with slack

- Status: accepted (2026-11-26). The smartest model that fits, and only
  one option.
- One model, the strongest that the connected machines hold as one copy
  with some slack so no host saturates. Today: Qwen3.8-Flash-Next 125B-A6B,
  UD-IQ3_XXS, pinned with `HYVERK_POOL_MODEL=qwen3.8-flash-next-iq3xxs`.
- Next step on the same model: UD-Q3_K_XL once mirrored to R2 and the
  machines have disk (`FILL_PCT=85`, `RAM=off`).
- Climbing to another model follows `roadmap/initiatives/model-ladder.md`.
- Supersedes 2026-11-22-fixed-model-clusters and 2026-11-24-pool-floor-q6.

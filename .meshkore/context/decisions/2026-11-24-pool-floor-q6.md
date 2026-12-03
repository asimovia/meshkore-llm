# 2026-11-24 — Floor model: Qwen3.6 35B-A3B at Q6_K while two machines are guaranteed

> **Superseded by 2026-11-26-smartest-model-that-fits: the 35B Q6_K is no longer served.**

**Decision.** The pool must work with two machines online; the
model is sized for that. The 35B-A3B Q8_0 (43.5 GB with cache) on two
everyday 48 GB laptops swapped on both (swap 94–95 % full) and served at
1.5–5 tok/s; a Tetris explanation took 8.5 min, 5 of them thinking. The
same model at Q6_K (29.3 GB file, 33.7 GB with cache) is the floor and the
hub pins it (`HYVERK_POOL_MODEL`). The Q8_0 stays in the catalog and in our
mirror; the pin is removed once three or four machines stay online. The
interest remains models larger than one machine can run.

Amends 2026-11-23-pool-minimum-model (35B-A3B Q8 minimum). Mirror rule of
2026-11-22 applies: the Q6_K is in R2 (sha256 4fe53b14…f043, verified in
stream), Hugging Face is the upstream fallback.

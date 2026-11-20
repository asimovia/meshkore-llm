---
title: Product
updated: 2026-11-20
---

# Product

- Shared coding model, fine-tuned and served by donated CPU/GPU.
- Base model: Qwen2.5-Coder-7B-Instruct (28 layers).
- Training: layer-sharded LoRA.
- Inference: layer ranges on contributor GPUs (Metal, CUDA, or CPU).
- A user runs the coordinator, then points nodes at it.
- No hosted Hyverk endpoint is part of this repo.

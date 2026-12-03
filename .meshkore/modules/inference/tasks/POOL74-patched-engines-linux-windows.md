---
id: POOL74
title: "Patched llama.cpp for Linux and Windows (CUDA, Vulkan, CPU) in CI"
status: todo
priority: medium
owner: llm
category: inference
initiative: pool-trust-and-balance
created: 2026-12-02
updated: 2026-12-02
tags: [engine, ci, disk]
depends_on: [POOL71]
blocks: []
---

POOL71 phase 2 ships for macOS heads: there the engines are built from
packaging/llama.cpp/meshkore-b12606.patch (scripts/build-llama-macos.sh).
Linux and Windows still use llama.cpp's own release builds. A node there
reports `share_only_head: false`, so the planner makes it head only of a
model complete on its disk (rule, tested).

To do:
- The CI jobs build the tag with the patch, the same way the macOS script
  does:
  - Linux: CPU and Vulkan (with the Vulkan SDK), CUDA (with the toolkit);
  - Windows: CPU and Vulkan (with the Vulkan SDK), CUDA.
- Write engines/MESHKORE_PATCHES, pinned in SHA256SUMS.
- Windows sparse files: mark the head's files sparse (FSCTL_SET_SPARSE)
  before setting their size; until then the node keeps Windows out of
  phase 2.
- The same end-to-end proof as on the Mac (same answer as the whole file,
  plus the two negative controls) on each platform.

---
name: chipdoc
description: Query SVD-first, PDFium-verified hardware registers, bitfields, write side-effects (woclr/woset/wot), pin-mux alternate functions, electrical specs, and errata from the out-of-tree chipdoc v2 store.
disable-model-invocation: true
---

# `chipdoc` v2

Use `chipdoc` instead of reading raw datasheets or TRMs directly. All stores live out-of-tree (`%LOCALAPPDATA%\chipdoc\store\v2`, `$XDG_CACHE_HOME/chipdoc/store/v2`, or `--store-dir .audit/chipdoc/`).

## Commands

```text
chipdoc ingest [--device <id>] [--svd <file.svd>] [--pdf <manual.pdf>...] [--force]
chipdoc status --json
chipdoc reg <query> [--device <id>] [--on-write woclr|woset|wot] [--limit 20] --json
chipdoc pin <query> [--device <id>] [--limit 25] --json
chipdoc table <query> [--device <id>] [--category pin_mux|electrical|register_map|bitfield|errata] [--row-filter <pat>] [--show] --json
chipdoc electrical <query> [--device <id>] [--limit 25] --json
chipdoc errata <query> [--device <id>] [--limit 25] --json
chipdoc search <query> [--device <id>] [--kind register|pin|electrical|table|errata] --json
chipdoc verify <device_id> --json
chipdoc bench-store [--iterations 50] --json
chipdoc schema --target bundle|query --json
```

## Calibration Rules

- Always check `calibration.verdict` and `calibration.score` before trusting PDF-only register coverage.
- Check `on_write` (`none`, `woclr`, `woset`, `wot`) before emitting read-modify-write code (`|=`, `&=`).
- Never emit or commit `output/*.md` or intermediate IR dumps unless explicitly requested.

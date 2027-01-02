# Outstanding Questions

> **Purpose:** Consolidated list of remaining open questions across songwalker-core and game-walker plans.  
> **Last updated:** 2025-03-13

---

## 1. State-Driven Songs & Emulator Integration

| # | Question | Source |
|---|----------|--------|
| 1.1 | **Decoder choice** — Which MP3 decoder supports frame-by-frame / block-aligned decode in Rust/WASM? Evaluate minimp3, mp3dec, symphonia for streaming use. | [emulator_platform_requirements.md](emulator_platform_requirements.md), [state_driven_songs.md](feature_requests/state_driven_songs.md) |
| 1.2 | **Preserve-frequency API** — Exact syntax for "preserve frequency when changing speed" as common library feature. | [state_driven_songs.md](feature_requests/state_driven_songs.md) |
| 1.3 | **Implementation order** — process_block first, then state logic, then prerendered? Or minimal path (e.g. batch prerendered only) first? | — |
| 1.4 | **songwalker-js evolution** — Current SongPlayer pre-renders full songs. Real-time playback requires new client API. How does songwalker-js evolve? | — |

---

## 2. Retro Synth (NES/GB)

| # | Question | Proposal | Source |
|---|----------|----------|--------|
| 2.1 | **Frequency quantization vs. musicality** — Real NES/GB can't hit exact pitches (e.g. A4 = 440 Hz). Emulate pitch inaccuracy or allow exact tuning? | `period_quantize: bool` flag, default off for musicality, on for authenticity. | [retro_synth_plan.md](retro_synth_plan.md) |
| 2.2 | **Frame sequencer timing** — Hardware clocks at CPU fractions; 44100 Hz doesn't align. Snap to sample boundaries or sub-sample accuracy? | Snap to sample boundaries — difference inaudible. | [retro_synth_plan.md](retro_synth_plan.md) |
| 2.3 | **DPCM priority** — NES DPCM overlaps with sampler. Implement as retro oscillator or use sampler with DPCM preset? | Defer; use sampler. | [retro_synth_plan.md](retro_synth_plan.md) |
| 2.4 | **Channel count enforcement** — NES: 5, GB: 4. Enforce when using full-system preset? | No enforcement; document constraints. | [retro_synth_plan.md](retro_synth_plan.md) |
| 2.5 | **Wave RAM** — GB wave RAM writable during playback (glitch effects, LSDj streaming). Support or ignore? | Ignore for now; possibly add `wave_table_modulation` later. | [retro_synth_plan.md](retro_synth_plan.md) |

---

## 3. Cursor-Aware / Streaming (cursor_aware_plan)

| # | Question | Default / Notes | Source |
|---|----------|-----------------|--------|
| 3.1 | **SongRunner in WASM** — Persist across JS calls. (a) Return full buffer each call; (b) WASM-side global + `step()`/`render_block()`; (c) AudioWorklet + SharedArrayBuffer? | Start (a) for offline; add (b) for real-time. | [cursor_aware_plan.md](cursor_aware_plan.md) |
| 3.2 | **Existing song migration** — Tracks becoming async will change overlap behavior. Check songs in site/library. | Needs audit. | [cursor_aware_plan.md](cursor_aware_plan.md) |
| 3.3 | **Performance of `cursor_context()`** — Full compile on every piano keypress may lag for large songs. | Cache keyed by hash; or incremental. | [cursor_aware_plan.md](cursor_aware_plan.md) |

---

## 4. Keyboard Prototype (Hardware)

| # | Question | Source |
|---|----------|--------|
| 4.1 | Key count (25/37/49/61?) and whether velocity/aftertouch are required | [planned_keyboard_prototype.md](planned_keyboard_prototype.md) |
| 4.2 | UI style: knobs-first vs touchscreen-first (OLED for v0, TFT for v1) | [planned_keyboard_prototype.md](planned_keyboard_prototype.md) |
| 4.3 | Prototype batch size goal: 20 vs 50 vs 100 | [planned_keyboard_prototype.md](planned_keyboard_prototype.md) |
| 4.4 | Polyphony target: 16 vs 32 vs 64 voices on Daisy M7 | [planned_keyboard_prototype.md](planned_keyboard_prototype.md) |
| 4.5 | Audio I/O: line out only vs. line out + headphone + mic in | [planned_keyboard_prototype.md](planned_keyboard_prototype.md) |
| 4.6 | MIDI: USB-MIDI only vs. USB-MIDI + DIN MIDI (5-pin) | [planned_keyboard_prototype.md](planned_keyboard_prototype.md) |
| 4.7 | Sample memory budget: how many presets simultaneously in SDRAM? | [planned_keyboard_prototype.md](planned_keyboard_prototype.md) |
| 4.8 | `.sw` playback on firmware: required for v0, or deferred to v1? | [planned_keyboard_prototype.md](planned_keyboard_prototype.md) |

---

## 5. SongWalker Core (General)

| # | Question | Source |
|---|----------|--------|
| 5.1 | **Cargo.toml** — `edition = "2024"` — verify 2024 is stable; fallback to 2021 if needed. | [PLAN_STATUS.md](PLAN_STATUS.md) |
| 5.2 | **Chumsky parser** — Refactoring plan suggested Chumsky; current hand-rolled parser works. Revisit if grammar grows complex? | [refactoring_plan.md](refactoring_plan.md) |

---

## 6. Emulator Platform

See **[game-walker/docs/OUTSTANDING_QUESTIONS.md](../../game-walker/docs/OUTSTANDING_QUESTIONS.md)** for full list and resolved decisions. PPU snapshot investigation complete — RustyNES has data internally but no public API; PR or fork needed. jgenesis: inspect SNES backend.

---

## References

| Plan | Path |
|------|------|
| GameWalker requirements | [emulator_platform_requirements.md](emulator_platform_requirements.md) |
| State-driven songs | [feature_requests/state_driven_songs.md](feature_requests/state_driven_songs.md) |
| Retro synth | [retro_synth_plan.md](retro_synth_plan.md) |
| Cursor-aware | [cursor_aware_plan.md](cursor_aware_plan.md) |
| Keyboard prototype | [planned_keyboard_prototype.md](planned_keyboard_prototype.md) |
| Plan status | [PLAN_STATUS.md](PLAN_STATUS.md) |
| Refactoring | [refactoring_plan.md](refactoring_plan.md) |

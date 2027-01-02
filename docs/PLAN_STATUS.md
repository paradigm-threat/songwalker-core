# SongWalker Core — Plan Status

> **Last updated:** 2025-03-13  
> **Version:** 0.1.1  
> **Tests:** 164 passing

---

## 1. Feature Completion Status

| Feature | Status | Notes |
|---------|--------|-------|
| **Lexer** | ✅ Complete | Hand-rolled tokenizer; note/modifier context |
| **Parser** | ✅ Complete | Recursive descent → typed AST |
| **Compiler** | ✅ Complete | AST → EventList; strict/relaxed modes |
| **DSP: Oscillator** | ✅ Complete | Sine, square, saw, triangle; PolyBLEP anti-aliasing |
| **DSP: Envelope** | ✅ Complete | ADSR |
| **DSP: Filter** | ✅ Complete | Biquad (LP/HP/BP/Notch/Peaking); not wired into voice chain |
| **DSP: Sampler** | ✅ Complete | Multi-zone, drum kit mode |
| **DSP: Composite** | ✅ Complete | Layer, split, chain modes |
| **DSP: Effects** | ✅ Complete | Delay, reverb, chorus, compressor |
| **DSP: Mixer** | ✅ Complete | Soft-clip output |
| **Preset system** | ✅ Complete | Loader, cache, manager, types; catalog feature |
| **WASM bindings** | ✅ Complete | compile_song, render_song_wav, render_song_samples_with_presets |
| **Cursor context** | ✅ Complete | get_instrument_at_cursor for editor |
| **Single-note preview** | ✅ Complete | render_single_note for piano keyboard |
| **Retro synth (NES/GB)** | 📋 Planned | See [retro_synth_plan.md](retro_synth_plan.md) |
| **Prerendered WAV** | ✅ Complete | `loadWav("url")` in .sw; `decode_wav` WASM; `extract_wav_refs`; host fetches, decodes, registers as preset |
| **State-driven songs** | ✅ Complete | `process_block`, `StateSnapshot`, `RealtimeSession`, `loadSong`/`playSong`/`playSongIfChanged`; `when`/`state.x`/`prev(state.x)` in .sw parser; runtime evaluation in process_block |
| **Filter in voice chain** | ⏳ Pending | BiquadFilter exists but not wired |

---

## 2. Test Coverage

| Module | Tests | Coverage focus |
|--------|-------|----------------|
| Lexer | 10 | Tokenization, edge cases |
| Parser | 13 | AST structure |
| Compiler | 34 | Event generation, timing |
| DSP (engine, voice, renderer) | 29 | Full pipeline, effects |
| Preset (types) | 16 | Roundtrip, playback rate |
| Tuner | 10 | Pitch detection |
| Reverb, chorus, delay, compressor | 4 each | Effect behavior |

**Gaps:** No integration tests for WASM; no snapshot tests for audio output; no fuzz testing for parser.

---

## 3. Recommendations

### 3.1 Refactoring

- **Unify error types:** `SongWalkerError` (Lex, Parse) vs compiler `String` errors. Add `CompileError` variant with span info; use `ariadne` for user-facing diagnostics.
- **Extract CompileError:** Compiler returns `Result<_, String>`. Replace with `Result<_, CompileError>` carrying span, suggestion.
- **Split lib.rs:** ~330 lines; move WASM-specific types (`WasmLoadedPreset`, etc.) to `wasm.rs` or `bindings.rs`.
- **Filter integration:** Wire `BiquadFilter` into `Voice` chain; add `filter` field to `InstrumentConfig` / preset schema.

### 3.2 Different Directions

- **Streaming render:** Current `render()` produces full buffer. For long songs / web, consider chunked or streaming API.
- **Real-time engine:** `AudioEngine` is batch-only. For VSTi/standalone, consider `process_block()` style API.
- **Chumsky parser:** [refactoring_plan.md](refactoring_plan.md) suggested Chumsky; current hand-rolled parser works. Revisit if grammar grows complex.

### 3.3 Cleanup

- **Cargo.toml:** `edition = "2024"` — verify 2024 is stable; fallback to 2021 if needed.
- **Unused deps:** Audit `reqwest`, `tokio`, etc. in optional features.
- **Deprecate `compile` vs `compile_strict`:** Document clearly; consider single API with mode flag.

### 3.4 Hardening

- **Panic audit:** Search for `unwrap()`, `expect()`; replace with `?` or explicit error handling.
- **Bounds checks:** Sampler zone lookup, preset registration; validate inputs.
- **WASM size:** Run `wasm-opt`; consider `opt-level = "z"` for release WASM.
- **Sample rate limits:** Validate 44.1k–192k; reject invalid values.

### 3.5 Unit Tests

- **Lexer:** Unicode, empty input, very long tokens.
- **Parser:** Malformed programs, nested tracks, edge modifiers.
- **Compiler:** Infinite loops (for/while), recursion depth, large event lists.
- **DSP:** Nyquist edge cases, DC offset, NaN/Inf guard.
- **Preset:** Invalid JSON, missing zones, corrupt sample data.
- **Snapshot:** Render known `.sw` → hash output; detect regressions.

### 3.6 Organization

- **docs/:** Consolidate plans; add `docs/ROADMAP.md` with prioritized backlog.
- **src/:** Consider `src/compile/` (lexer, parser, compiler) vs flat; current is fine.
- **dsp/:** `mod.rs` is large; split by concern if it grows.
- **preset/:** Well-structured; loader has many responsibilities — consider `loader/` submodule.

---

## 4. What Should Be Done Next

### Immediate (1–2 weeks)

1. **Wire filter into voice chain** — BiquadFilter exists; add to `Voice`, preset schema, `InstrumentConfig`.
2. **Add CompileError type** — Replace compiler `String` errors with structured `CompileError { message, span }`.
3. **Snapshot test** — Pick 2–3 canonical `.sw` files; render to WAV; store hash; CI asserts no change.
4. **Panic audit** — Grep `unwrap`/`expect`; fix or document.

### Short-term (1 month)

5. **State-driven songs** — Implement `loadSong`, `when state.x` in parser/compiler (see feature request). `process_block` + `StateSnapshot` + WASM `RealtimeSession` done; tested in game-walker.
6. **Retro synth Phase 1** — Duty cycle, LFSR noise, wavetable (see retro_synth_plan).
7. **Expand unit tests** — Parser edge cases, compiler error paths, preset loader failures.
8. **Split lib.rs** — Move WASM types to `wasm.rs`.

### Medium-term (2–3 months)

9. **Retro synth Phases 2–3** — Hardware envelope, NES/GB presets.
10. **Streaming / chunked render** — For web long-song support.
11. ~~**Real-time process_block**~~ — Done. `AudioEngine::process_block`, `RealtimeContext`, WASM `RealtimeSession`.
12. **Fuzz testing** — Parser fuzz target.

---

## 5. Related Plans

| Plan | Path | Status |
|------|------|--------|
| **GameWalker requirements** | [emulator_platform_requirements.md](emulator_platform_requirements.md) | Requirements spec — blocks game-walker Phase 4 |
| **Outstanding questions** | [OUTSTANDING_QUESTIONS.md](OUTSTANDING_QUESTIONS.md) | Consolidated open questions across all plans |
| State-driven songs | [feature_requests/state_driven_songs.md](feature_requests/state_driven_songs.md) | Requested |
| Refactoring | [refactoring_plan.md](refactoring_plan.md) | Partially done (Rust core, WASM, CLI exist) |
| Retro synth | [retro_synth_plan.md](retro_synth_plan.md) | Proposal |
| Preset system test | [preset_system_test_plan.md](preset_system_test_plan.md) | In progress |
| Cursor-aware | [cursor_aware_plan.md](cursor_aware_plan.md) | Implemented (get_instrument_at_cursor) |
| Keyboard prototype | [planned_keyboard_prototype.md](planned_keyboard_prototype.md) | TBD |

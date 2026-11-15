# GameWalker Requirements — SongWalker-Core Dependencies

> **Purpose:** Everything game-walker needs from songwalker-core to be usable.  
> **Status:** Requirements specification — implementation tracked in [state_driven_songs.md](feature_requests/state_driven_songs.md) and [PLAN_STATUS.md](PLAN_STATUS.md).  
> **Source:** [game-walker/PLAN.md](../../game-walker/PLAN.md)  
> **Implementation order:** Complete songwalker-core requirements first, then test in game-walker.

---

## 1. Executive Summary

GameWalker runs NES/SNES emulators, monitors game state (RAM → variables), mutes ROM music channels, and uses SongWalker for alternate BGM. For this to work, **songwalker-core must support state-driven songs** — songs that load other songs and react to external state changes in real time.

Without this feature, SongWalker cannot be driven by game state and game-walker Phase 4 (SongWalker Integration) cannot proceed.

---

## 2. Required Capabilities

### 2.1 State-Driven Songs (Critical)

| Capability | Description | Emulator use |
|------------|-------------|--------------|
| **Dynamic song loading** | A parent song or host can load and play sub-songs (e.g. `loadSong("level1_bgm")`). | Game has multiple BGM tracks; switch by `song_id` or `level`. |
| **State reactivity** | Songs respond to external state (e.g. `when state.song_id == 3 → playSong("boss")`). | StateMonitor feeds `song_id`, `level`, `in_menu`, etc. each frame. |
| **Seamless switching** | When state changes, transition or swap the active song without manual intervention. | Entering boss fight → switch to boss BGM; leaving → return to area music. |

**Reference:** [feature_requests/state_driven_songs.md](feature_requests/state_driven_songs.md)

---

### 2.2 State API / Host Integration

| Requirement | Description |
|-------------|-------------|
| **State input** | External state (from JS/WASM) passed into the engine. Shape: flat key-value (e.g. `song_id`, `level`, `hp`, `in_menu`). Typed: number, string, bool. |
| **Update rate** | 60 Hz. Songs may wait arbitrarily before executing a note. |
| **WASM bindings** | Host (emulator-client) can: `setState(snapshot)`, `playSong(id)`, `switchToSong(id)`. Or song selection logic lives in `.sw` and reads state. |

**Current:** `setState`, `playSong`, `playSongIfChanged`, `loadSong` implemented. Host-driven and song-driven (`when`/`state.x` in .sw) both work.

---

### 2.3 Real-Time Rendering (Required)

| Mode | Current | Needed |
|------|---------|--------|
| **Batch render** | Full song pre-rendered; play via AudioBufferSourceNode. | Still useful for editor; not suitable for real-time switching. |
| **Real-time / process_block** | Implemented. | `RealtimeSession.processBlock`, `create_realtime_context`. |

**Requirements:**

- **Real-time render** — Engine produces audio in fixed-size blocks. Block size is configurable. Host calls `process_block(state) → samples` each frame or worklet cycle.
- **State ahead of buffer** — Host passes state *before* each buffer is rendered. Engine evaluates `if`/`when` logic using that state to decide what to play in the upcoming buffer.
- **No batch dependency** — Decisions are made per-block, not at compile time. State can change mid-song.

---

### 2.4 Complex Conditional Logic (Required)

Users need **override logic** — game says "play battle" but we want to keep playing world map.

**Example scenario:**

- World map song is playing.
- Game triggers battle song (e.g. `song_id` changes to battle).
- User preference: don't play battle songs.
- **Result:** Continue playing world map; ignore battle and battle-victory triggers.

**Required capabilities:**

| Capability | Description |
|------------|-------------|
| **Complex if/when** | Nested conditions, `and`/`or`, negation. E.g. `when state.song_id in [battle, battle_victory] → keep current` or `if state.song_id == battle then continue else playSong(state.song_id)`. |
| **Override / ignore** | Logic can say "don't switch" — keep current song even when game requests a different one. |
| **No restart on same song** | If level reloads and `song_id` is unchanged, don't restart the song — continue from current position. |

**`when` keyword:** Triggers on state *change* only — avoids retriggering an already playing song. Combine with `switch` and/or `if` as needed. Deterministic; only one song at once.

**Example logic (hypothetical):**

```sw
// Keep world map during battle; otherwise follow game
when state.song_id in [BATTLE, BATTLE_VICTORY] → continue   // override
when state.song_id != prev(song_id) → playSong(state.song_id)  // else switch
// Same song_id → no action (when doesn't fire)
```

---

### 2.5 Audio Routing (Emulator Host Side)

GameWalker handles:

- **ROM audio:** Mute music channels per config; keep SFX (DPCM on NES, etc.)
- **SongWalker BGM:** SongWalker output mixed with ROM output (SFX only)
- **Mix:** Web Audio API; AudioWorklet for SongWalker; single worklet for ROM + SongWalker mix

**SongWalker responsibility:** Produce BGM audio output. No change to SongWalker's output format; host handles mixing.

---

### 2.6 Prerendered Audio Files (Required)

Audio files (MP3, WAV, etc.) **load like instruments** and play back as the channel instrument.

| Requirement | Description |
|-------------|-------------|
| **Load as instrument** | `.sw` loads files from URL/path. Assign to track as primary instrument. A note triggers 1× playback; other notes change playback speed. Optional: preserve frequency when changing speed. |
| **Two at once** | Load both files, trigger two tracks simultaneously with each song as primary instrument for each track. |
| **Unified with retro** | Prerendered and retro synth (NES/GB) are interchangeable within `.sw` — both are instrument types. |
| **Mapping in .sw** | All song/track mapping lives in the `.sw` song code, not in external config. |

#### Streaming architecture (12+ tracks, minimal memory)

`.sw` loads files from URL/path. A song may reference many tracks (e.g. 12 MP3s). They must be **ready to stream** but **not fully loaded into memory**.

| Principle | Approach |
|-----------|----------|
| **Ready to stream** | Open file handles / initiate fetches for all configured tracks. Parse headers only (duration, sample rate). No PCM decode until track is selected. |
| **Decode only active track** | One decode pipeline: MP3 bytes → decoder → small ring buffer → process_block output. Only the currently playing track is decoded. |
| **Block-aligned decode** | Decoder runs on-demand: when process_block needs N samples, decode just enough MP3 frames to produce N samples. No large ahead-of-time buffer. |
| **Switch cost** | On track switch: stop decode of old track; open/seek new stream; start decode. First block may have ~1–2 frame latency. Optional: prefetch first chunk of likely-next tracks when idle. |
| **Memory** | 12 tracks × (file handle + tiny header state) ≈ KB. One decode buffer (e.g. 2× process_block size) for active track. No full-file decode. |

**Pipeline:** `File/URL → stream reader → MP3 frame decoder → PCM ring buffer (minimal) → process_block output`

**Web:** Use `fetch()` with streaming body or `ReadableStream`; pipe chunks to decoder. Avoid loading entire Response into memory.

---

## 3. Optional / Complementary

### 3.1 Retro Synth (NES/SNES)

| Item | Relevance |
|------|------------|
| **retro_synth_plan.md** | NES (2A03) and Game Boy oscillators; duty cycle, LFSR noise, wavetable, DPCM. |
| **Emulator use** | Retro synth and prerendered MP3/WAV are both needed; interchangeable within `.sw`. |

### 3.2 ROM Song Extraction (Phase 8)

Emulator-platform plans NSF/SPC extraction → SongWalker EventList or MML. That would feed songwalker-core with structured song data. Separate from state-driven playback; both can coexist.

---

## 4. Design Decisions (Resolved)

| Topic | Decision |
|-------|----------|
| **Songs as instruments** | Songs/audio files load like instruments and play back as the current channel instrument. To play 2 audio files at once: load both in `.sw`, trigger two tracks simultaneously with each song as the primary instrument for each track. A note represents 1× playback; other notes change playback speed. Optional: preserve frequency when changing speed (common library feature). |
| **State update rate** | 60 Hz — songs may wait arbitrarily before executing a note. |
| **`when` keyword** | Deterministic callback; forces only one song at once. Combine with `switch` and/or `if` as needed. `when` triggers a track on state *change* — avoids retriggering an already playing song. |
| **Config location** | Where all app config lives; default `~/clevertree/emulation/`. |
| **Block size** | Configurable. |
| **MP3 as instrument** | MP3 streams are triggered like instruments — loaded, assigned to track, note triggers playback. |
| **File loading** | `.sw` file loads files from URL/path sources. |
| **No restart** | Rely on `when` (triggers on change only) to avoid retriggering. |
| **Sample rate / base note** | Base note plays any sample at its native frequency and mixes into the final stream. |
| **Mapping** | All song/track mapping exists in the `.sw` song code. |
| **Retro + prerendered** | Both needed; interchangeable within `.sw`. |
| **Filter in voice chain** | Yes — wire BiquadFilter. |
| **AudioWorklet** | **Recommendation:** Use AudioWorklet for SongWalker output. Lower latency than ScriptProcessor; runs off main thread. SongWalker WASM runs in worklet; host passes state each block. |

---

## 5. Open Design Questions

See [OUTSTANDING_QUESTIONS.md](OUTSTANDING_QUESTIONS.md) for the consolidated list. Key remaining:

1. **Decoder choice** — Which MP3 decoder supports frame-by-frame / block-aligned decode in Rust/WASM? minimp3, mp3dec, symphonia — evaluate for streaming use.

---

## 6. Implementation Priorities

| Priority | Item | Blocks |
|----------|------|--------|
| **P0** | State-driven songs | game-walker Phase 4 |
| **P0** | State API (setState, playSong) | game-walker Phase 4 |
| **P0** | Multiple song playback / switching | game-walker Phase 4 |
| **P1** | Seamless transitions (crossfade) | UX polish |
| **P1** | Preloading | Avoid hitches |
| **P2** | Retro synth | Optional aesthetic |
| **P0** | Real-time process_block | Required for state-ahead-of-buffer |
| **P0** | Complex if/when (override, no-restart-on-same) | User scenarios (e.g. skip battle songs) |
| **P0** | Load & play prerendered audio (MP3, WAV, etc.) | Per-game configs with prerendered tracks |

---

## 7. Script Responsibility Split

| System | Handles | Language |
|--------|---------|----------|
| **SongWalker** | All audio scripts — song selection, state reactivity, if/when for music | `.sw` (music notation + state logic) |
| **GameWalker** | All non-audio — emuscript (`.ems`) configures/loads built-in UI per game, input injection, macros, overlays, state monitoring | emuscript; no music notation |

**Flow:** GameWalker feeds `StateSnapshot` to SongWalker. SongWalker evaluates its `.sw` logic (complex if/when, override rules) and decides what to play. Emulator scripts never call `playSong` — that logic lives entirely in SongWalker.

**Example — Emulator script** (input/macro only):

```javascript
on song_change {
  if (state.song_id == 10) { runMacro("boss_intro"); }  // duck during boss intro
}
on frame {
  if (state.in_menu == 1) { showOverlay("inventory"); }
}
```

**Example — SongWalker `.sw`** (audio only; songs load as instruments, `when` triggers on change):

```sw
loadSong("world_map", "assets/zelda_overworld.mp3")
loadSong("boss", "assets/zelda_boss.mp3")
when state.song_id in [BATTLE, BATTLE_VICTORY] → continue
when state.song_id != prev(song_id) → playSong(state.song_id)  // triggers track with song as instrument
```

---

## 8. References

| Document | Path |
|---------|------|
| GameWalker plan | [game-walker/PLAN.md](../../game-walker/PLAN.md) |
| State-driven songs feature request | [feature_requests/state_driven_songs.md](feature_requests/state_driven_songs.md) |
| SongWalker core plan status | [PLAN_STATUS.md](PLAN_STATUS.md) |
| Retro synth plan | [retro_synth_plan.md](retro_synth_plan.md) |

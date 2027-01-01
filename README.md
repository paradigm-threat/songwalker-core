# SongWalker

> A music programming language — write songs as code.

**[songwalker.net](https://songwalker.net)**

## What is SongWalker?

SongWalker is a minimalist music programming language with a built-in synthesizer. Write melodies using note names, durations, tracks, and loops — then play them instantly in your browser or export to WAV.

The compiler and audio engine are written in Rust, compiled to WebAssembly for the browser and available as a native CLI for offline rendering.

## Quick Example

```
const synth = Oscillator({type: 'triangle'});
song.beatsPerMinute = 140;

melody();

track melody() {
    track.instrument = synth;
    track.noteLength = 1/4;

    C4 /4
    E4 /4
    G4 /4
    C5 /2

    B4 /4
    G4 /4
    E4 /4
    C4 /2

    4
}
```

## Simultaneous voices and kits

Adjacent notes play at the current position. Spaces and line breaks can separate them. Write a duration on its own to advance. The @ modifier controls audible length. A chord such as [C4 E4 G4]@1 sets a shared length, and individual members can override it.

A playable track can be a reusable chord, lead, or drum pattern. Give kits stable voice IDs and keep the songwriter’s aliases in the source. For example, kit.noteNames = { k: { voiceId: "kick", note: "C2" } } maps k to the kit’s kick trigger. A legacy key map can use k: "C2". Use a pinned library revision for published projects. Importing a kit’s suggestions writes the mapping into the song.

## Pitch targets and track effects

A pitch suffix moves the reference pitch of a note, a chord, or a track call. The first
written note is the reference for a chord. A track uses its `track.root`, which defaults
to A4. The suffix leaves velocity, gate, and wait unchanged.

```songwalker
const target = C4;
const echo = Delay({beats: 3/4, feedback: 0.28, mix: 0.14});
const room = Reverb({roomSize: 0.42, damping: 0.5, mix: 0.12});

phrase(target) 2;
phrase()^G4 2;

track phrase(pitch = track.root) {
    track.root = A4;
    track.transpose = pitch;
    track.effects = [echo, room];
    A4@0.5 1
    E5@0.5 1
}
```

The first call plays C4 and G4. The suffix on the second call plays G4 and D5.
`[A4 E5]^C4 1` plays C4 and G4 together. `A4^target 1` plays the target pitch
as a single note. Named kit hits keep their original trigger keys.

Declare `track.root` and `track.transpose` before the first note or nested call.
Pitch changes are local to each invocation and inherited by its children. A
call-site suffix takes precedence over that invocation's transpose assignment.

Each call uses its own active effects. Every note keeps the ordered chain it
had at note-on. Use `song.endMode = "tail"` to let effects decay after the last note.

## Isolated track state

Each call inherits its own instrument, note length, pitch scope, tempo, tuning, gain, and ordered effects.
`song.beatsPerMinute` and `song.tuningPitch` set the song defaults. A track can override them.
The wait after a call uses the caller's tempo. The child uses its own tempo for its waits.

```songwalker
song.beatsPerMinute = 120;
const echo = Delay({beats: 1/4, feedback: 0.25, mix: 0.2});
const pad = Oscillator({type: "sine"});
phrase() 2;

track phrase() {
    track.instrument = pad;
    track.beatsPerMinute = 60;
    A4@3
    1
    track.effects.push(echo);
    E5@2
    1
    track.effects = [];
    C5@1
}
```

Each note keeps its instrument and route through release. Here the held A4 stays dry and E5 retains its echo after the array is cleared.
An explicit `song.*` assignment in a track takes effect at that track's current position. Song and track properties can hold numeric values and pitch targets. At the same position, calls run in launch order, with statements in source order within each call.

## Features

- **Minimalist notation** — `C4 /4` plays middle C for a quarter beat
- **Instruments** — built-in oscillator presets with ADSR envelopes
- **Independent tracks** use named instruments assigned inside each track and can run in parallel.
- **Control flow** — bounded integer loops, numeric constants, and nested track calls
- **Modifiers** — velocity (`*90`), audible duration (`@1/4`), rests (standalone numbers)
- **Chords** — simultaneous notes in one step
- **Pure Rust DSP** — deterministic audio across all platforms (anti-aliased PolyBLEP oscillators, ADSR envelopes, biquad filters)
- **WAV export** — from the browser or the CLI
- **Monaco editor** — syntax highlighting, autocomplete, keyboard shortcuts

## Project Structure

```
songwalker_core/    Rust library — parser, compiler, DSP engine
songwalker_cli/     CLI binary — offline rendering to WAV
songwalker_web/     Web editor — Vite + Monaco + WASM
docs/               Language docs and plans
archive/            Legacy codebase
```

## Getting Started

### Web Editor

Visit **[songwalker.net](https://songwalker.net)** — no install needed.

### CLI

```bash
# Render a song to WAV
cargo run --manifest-path songwalker_cli/Cargo.toml -- song.sw output.wav

# Check syntax
cargo run --manifest-path songwalker_cli/Cargo.toml -- --check song.sw

# Print AST
cargo run --manifest-path songwalker_cli/Cargo.toml -- --ast song.sw
```

### Development

```bash
# Run Rust tests (68 tests)
cd songwalker_core && cargo test --locked

# Build WASM
cd songwalker_core && wasm-pack build --target web --out-dir ../songwalker_web/src/wasm

# Dev server
cd songwalker_web && npm run dev

# Production build
cd songwalker_web && npm run build
```

## Language Reference

### Notes
```
C4          Play C4 with default duration
C4 /4       Play C4, step 1/4 beat
Eb3 /2      Play E-flat 3, step 1/2 beat
F#5 2       Play F-sharp 5, step 2 beats
```

### Modifiers
```
C4*90 /4    Velocity 90 (out of 127)
C4@1/8 /4   Audible duration 1/8 beat, step 1/4 beat
```

### Rests

A duration on its own advances the track without starting a note. Put it on its
own line or separate it from the previous note, chord, or call with a semicolon.
For example, `C4 /4; 1/2 E4 /4` leaves half a beat between the two notes.

```
4           Rest for 4 beats
1/2         Rest for half a beat
.           Rest for the current default note length
..          Rest for twice the current default note length
```

For a song that spells rests with `rest`, use **Convert legacy song** in the
web editor or `songwalker_cli migrate-rests old.sw converted.sw` before playing.
The same command accepts an old and new `.swa` path for a Songwalker archive.

### Tracks

Call a track by name to schedule a part. Calls on the same beat can play together.

### Variables

Declare shared values once at song level. For example, one envelope setting can be reused across instruments.

```
const swell = 4;
const synth = Oscillator({type: 'square', attack: swell, release: 6, gain: 0.35});
```

### Instruments

Declare each sound as a song-level `const` with `Oscillator({...})` or
`loadPreset("Library/Instrument")`. Assign that name with `track.instrument`
at the start of each track that plays it. Keeping the assignment next to the notes
makes the sound explicit in Code and gives Tracker a named instrument column.

```
const lead = Oscillator({type: 'sawtooth', attack: 0.01, release: 0.4});
const bass = Oscillator({type: 'square', sustain: 0.8});
song.beatsPerMinute = 140;

melody();
bassline();

track melody() {
    track.instrument = lead;
    track.noteLength = 1/4;
    C4 /4  E4 /4  G4 /4
}

track bassline() {
    track.instrument = bass;
    C2 /2  G2 /2
}
```

Use `pitchEnvelope` for tuned kicks, falling subs, or a short pitch attack.
Its ADSR times are in seconds and its signed `depth` is in cents. A zero sustain
settles back to the written pitch. The envelope restarts for each new note and
combines with live pitch bend.

```javascript
const kick = Oscillator({
    type: "sine", gain: 0.85, attack: 0.002, decay: 0.23, sustain: 0, release: 0.05,
    pitchEnvelope: { attack: 0, decay: 0.08, sustain: 0, release: 0.03, depth: 3000 }
});
```

Pass an instrument as a track parameter when the same function deliberately plays
different sounds in different calls. Tracks may also inherit settings from their
caller. A finite score sets one tempo and tuning at beat zero.

Supported waveforms include `sine`, `square`, `sawtooth`, `triangle` (default), and `additive`.

**ADSR envelope options:** `attack`, `decay`, `sustain`, `release` (in seconds/level)

**Other options** include `detune` in cents and `gain` from 0 to 1. `mixer` is a compatibility spelling of `gain`.

An additive oscillator accepts one to sixteen `partials` from 0 to 1, in harmonic order. `brightness` scales the higher harmonics. The same oscillator runs in live playback, seeking, and export.

`tremoloRate` sets the shared modulation rate in Hz (0.01 to 20). `tremoloDepth` controls amplitude (0 to 1). `vibratoDepth` sets peak pitch deviation in cents (0 to 100). `filterMotion` sets peak cutoff deviation in octaves (0 to 2) and requires a `lowpass` cutoff in Hz. All three depths default to zero. Modulation starts at the same phase on each note and resumes from the saved rendering state when you seek.

```songwalker
const pad = Oscillator({type: 'additive', partials: [1, 0.28, 0.14],
    gain: 0.12, attack: 1.5, release: 2.3, lowpass: 1200,
    tremoloRate: 0.4, tremoloDepth: 0.08, vibratoDepth: 12, filterMotion: 0.5});
```

String shorthand is also supported as `track.instrument = 'square';`.

## Finite score and playback

- `[C4, E4]*8@1/8 /4` plays both notes quietly for one eighth of a beat and advances by a quarter beat. A note's explicit velocity takes precedence over the chord velocity. `@1 /8` separates a one-beat gate from the eighth-beat step.
- `for (let i = 0; i < 3; i++) { C4 1 }` is a bounded compile-time repeat. Dynamic conditions and callbacks require a runtime playback plan.
- The score package stores resolved timing, notes, and resource references. The browser and native cursor can synthesize bounded PCM blocks. A seek restores sounding notes and effects from the nearest retained cursor checkpoint, or replays from zero.
- The CLI can serve an oscillator-only `.sw` or packaged score as an M3U source. A Music receiver may fetch a WAV byte range, which the host synthesizes on demand. The source does not require a pre-rendered audio file.

## State-driven playback

The Arrange editor can inspect a compiled timeline and place or move an existing phrase. Rust hosts can use `arrangement::inspect` and `arrangement::edit`. WebAssembly hosts have `SongDocument.arrangement()` and `SongDocument.edit_arrangement()`. An accepted edit returns the updated source, UTF-16 patches, and the new timeline. Moving a phrase preserves other calls and the scheduled settings they rely on.

Native and WebAssembly hosts can use a realtime session to select among preloaded scores
with top-level `when` callbacks. Playback starts when the host supplies a matching state
snapshot and uses the same renderer as finite scores. See the
[realtime host integration](docs/feature_requests/state_driven_songs.md#core-integration).

## Architecture

The entire audio pipeline runs in Rust:

1. **Lexer** — hand-rolled tokenizer with note/modifier context
2. **Parser** — recursive descent, produces typed AST
3. **Compiler** — AST → flat EventList with resolved timings
4. **DSP Engine** — PolyBLEP oscillators → ADSR envelopes → biquad filters → soft-clip mixer
5. **Renderer** — EventList → PCM samples → WAV

The same Rust code powers both the WASM web player and the native CLI renderer, guaranteeing identical output.

## License

MIT

---

> *"Perfection is achieved, not when there is nothing more to add,*
> *but when there is nothing left to take away."*
>
> — Antoine de Saint-Exupéry

See the [Songwalker archive format](docs/song-archive.md) for `.swa` packaging, source includes, and asset resolution.

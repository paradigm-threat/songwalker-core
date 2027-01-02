# Web DAWs

Living catalog of other browser music tools, contrasted with Songwalker on three axes:

1. **Song compatibility** — can a project file load, play, and round-trip?
2. **Instrument compatibility** — can a patch be reused, or only approximated?
3. **Notation format compatibility** — is the written music the same grammar?

Verdicts: `none`, `lossy bridge`, `partial`, `round-trip`.

Songwalker baseline used for every entry is at the bottom of this file. When the language or engine changes, update the baseline first, then re-check affected rows.

Checked dates are the day the sources were read, not a claim that the other project is frozen.

## Catalog

| Tool | Song | Instruments | Notation | Checked |
| --- | --- | --- | --- | --- |
| [BeepBox](#beepbox) | none | none | none | 2026-10-24 |

## BeepBox

- Site: [beepbox.co](https://www.beepbox.co)
- Source: [github.com/johnnesky/beepbox](https://github.com/johnnesky/beepbox) (MIT, John Nesky)
- App release read: 4.2.2 (2025-12-08)
- Song-data version on `master`: **9** (oldest URL still accepted: 2). This number is separate from the app version.
- Family: vanilla BeepBox only. Mods (JummBox, UltraBox, AbyssBox, and the rest) change instrument enums and often the URL alphabet. Treat a mod file as a different format until it is checked on its own.

### Song compatibility — none

BeepBox’s project is the song. The editor writes every edit into the page URL as a 6-bit alphabet string (`Song.toBase64String` / `fromBase64String`). The first character is the song-data version. The same document exports as JSON:

```json
{
  "format": "BeepBox",
  "version": 9,
  "scale": "expert",
  "key": "C",
  "introBars": 0,
  "loopBars": 4,
  "beatsPerBar": 8,
  "ticksPerBeat": 4,
  "beatsPerMinute": 150,
  "layeredInstruments": false,
  "patternInstruments": false,
  "channels": []
}
```

Each channel is `"pitch"` or `"drum"`, with `instruments`, `patterns`, `sequence` (pattern index per bar), and `octaveScrollBar` on pitch channels. Limits on current `master`: tempo 30–300, 3–16 beats/bar, 1–128 bars, 1–10 pitch channels, 0–5 noise channels, up to 4 layered instruments or 10 pattern instruments.

Also exports WAV, MP3, MIDI, and an HTML embed. JSON is the format meant for other programs. Mods are expected to change `format` so a foreign file is not mistaken for vanilla BeepBox.

Songwalker songs are `.sw` source. The shared engines export WAV. There is no MIDI file import or export; MIDI note numbers exist only inside the pitch math (`note_to_midi`, A4 = 69).

Nothing loads in either direction.

MIDI is the only format BeepBox already speaks that could become a bridge, and it would be lossy even after an importer exists:

- BeepBox arpeggio chord types become separate MIDI notes.
- Pitch pins, scale lock, pattern reuse, and the synth patch do not survive a MIDI file.
- Songwalker `when` / `state`, track parameters, and procedural loops do not fit BeepBox’s fixed bar grid.

### Instrument compatibility — none

Overlap is timbre vocabulary, not a patch format.

| Idea | BeepBox | Songwalker |
| --- | --- | --- |
| Basic waves | Chip waves: rounded, triangle, square, 1/4 pulse, 1/8 pulse, sawtooth, double saw, double pulse, spiky | `Oscillator` types: sine, square, sawtooth, triangle. ADSR, detune (cents), mixer gain |
| Pulse / unison | PWM, supersaw (7 voices) | No PWM or supersaw |
| FM | 4-operator FM, algorithm, feedback | No FM instrument |
| Additive | Harmonics (28 control points), spectrum | No additive editor |
| Pluck | Picked string (harmonics plus a sustain filter) | No plucked-string model |
| Drums | Noise waves (retro, white, clang, buzz, hollow) and drumset: 12 pitches, each with its own spectrum and filter envelope | Sampler drum-kit zones via `loadPreset`; no per-pitch spectrum drumset |
| Samples | Not in vanilla. Mods sometimes store samples in the chip-wave slot | `loadWav("url")`, multi-zone sampler presets (`loadPreset`, including FluidR3 GM names) |
| Layers | Up to 4 instruments sounding together on one channel | Composite presets in the engine (layer, split, chain), not a BeepBox instrument stack |
| Effects on the patch | Reverb, chorus, pan, distortion, bitcrush, note filter, echo, pitch shift, detune, vibrato, note transition, chord type | Engine has delay, reverb, chorus, and compressor. The `.sw` language does not yet expose them as instrument fields. Biquad filters exist and are not in the voice chain |

BeepBox instrument JSON follows `InstrumentType` order: chip, FM, noise, spectrum, drumset, harmonics, PWM, picked string, supersaw. That JSON is also the clipboard format for copy/paste. Songwalker preset JSON is a sampler/composite schema. Neither file is meaningful to the other synth.

A square or triangle can be approximated by ear. An FM patch, a drumset spectrum, or a FluidR3 zone cannot.

### Notation format compatibility — none

BeepBox notation is a piano roll stored as data, not a text language and not staff notation. It does not read or write MusicXML, ABC, or LilyPond. Songwalker does not either.

A BeepBox note in JSON:

```json
{
  "pitches": [36],
  "points": [
    { "tick": 0, "pitchBend": 0, "volume": 100 },
    { "tick": 1, "pitchBend": 0, "volume": 100 }
  ]
}
```

- `pitches` are scale-degree indices, not scientific pitch names. The sounding note depends on the song key, the song scale, and the channel octave.
- Scales lock the grid: pentatonic major/minor, ryukyu, pelog selisir, blues, ionian, aeolian, double harmonic major/minor, whole tone, chromatic (`expert`).
- Time is ticks inside a bar. `ticksPerBeat` is 3, 4, 6, 8, or 24 (freehand). Internal resolution is 24 parts per beat.
- `points` are pins: pitch bend in scale steps, plus a volume. The synth quantizes volume to four sizes (0–3) even though JSON writes 0–100.
- At most 4 pitches in a chord. Noise-channel pitches are 12 drum slots.
- Structure is patterns sequenced across bars, with a loop region (`introBars`, `loopBars`).

Songwalker notation is source text: absolute pitch and rational durations (`C4 /4`, `Eb3 /2`, `F#5 2`), velocity (`C4*90`), gate (`C4@1/8`), rests as bare numbers, chords, named tracks, loops, and `when` / `state`. There are no pitch-bend pins and no pattern index sequence.

`C4 /4` is not a BeepBox pitch index, and a BeepBox pitch index is not a note name until key, scale, and octave are applied.

## Songwalker baseline

Checked 2026-10-24 against `songwalker-core`.

**Songs.** `.sw` source compiled to an event list, then rendered. WAV export from the browser and the CLI. No project-file format besides the source. No MIDI file I/O.

**Instruments, language surface.** `Oscillator({type, attack, decay, sustain, release, detune, mixer})`, string shorthand (`'square'`), `loadWav("url")`, `loadPreset("name")`.

**Instruments, engine beyond the language.** Multi-zone sampler, drum-kit zones, composite layer/split/chain, delay, reverb, chorus, compressor. Biquad filter code is not wired into the voice. NES/GB retro synth is planned, not shipped.

**Notation.** Scientific pitch, beat-fraction durations, velocity and gate modifiers, numeric rests, chords, tracks with parameters, loops, `when` / `state` for host-driven playback. No staff, MusicXML, ABC, or LilyPond.

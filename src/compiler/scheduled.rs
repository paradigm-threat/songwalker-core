//! Musical-time execution for isolated track calls and song-wide writes.
//! The renderer consumes the resulting events through the finite score path.


use std::{cmp::Ordering, collections::BinaryHeap};

use super::*;

// Keep sub-sample musical precision while treating equivalent decimal sums
// such as 0.1 + 0.2 and 0.3 as the same scheduling instant.
fn moment(beat: f64) -> f64 {
    (beat * 1_000_000_000.0).round() / 1_000_000_000.0
}

pub(super) fn cursor_context(program: &Program, at: usize) -> Result<CursorContext, String> {
    let score = compile_for_editor(program)?.score;
    let track = program
        .statements
        .iter()
        .find_map(|statement| match statement {
            Statement::TrackDef {
                name,
                span_start,
                span_end,
                ..
            } if (*span_start..=*span_end).contains(&at) => Some(name),
            _ => None,
        });
    let preview = score
        .events
        .iter()
        .filter(|event| track.is_none() || event.track_name.as_ref() == track)
        .filter_map(|event| match &event.kind {
            EventKind::Note {
                instrument,
                state: Some(state),
                source_start,
                source_end,
                gate,
                ..
            } => Some((
                (*source_start).saturating_sub(at) + at.saturating_sub(*source_end),
                event.time,
                instrument,
                state,
                *gate,
            )),
            _ => None,
        })
        .min_by_key(|(distance, ..)| *distance);
    let timing = crate::package::score_timing(&score)?;
    Ok(match preview {
        Some((_, cursor_beat, instrument, state, gate)) => CursorContext {
            instrument: instrument.clone(),
            track_name: track.cloned(),
            note_length: gate * state.beats_per_minute / timing.bpm,
            bpm: state.beats_per_minute,
            tuning_pitch: state.tuning_pitch,
            cursor_beat,
        },
        None => CursorContext {
            instrument: InstrumentConfig::default(),
            track_name: track.cloned(),
            note_length: 1.0,
            bpm: timing.bpm,
            tuning_pitch: timing.tuning_hz,
            cursor_beat: 0.0,
        },
    })
}

#[derive(Clone)]
enum EffectDefinition {
    Compressor(crate::dsp::compressor::CompressorSettings, Option<String>),
    Delay {
        beats: f64,
        feedback: f64,
        mix: f64,
    },
    Reverb {
        room_size: f64,
        damping: f64,
        mix: f64,
    },
}

impl EffectDefinition {
    fn at_tempo(&self, bpm: f64) -> Result<Effect, String> {
        Ok(match *self {
            Self::Compressor(settings, Some(ref bus)) => Effect::Sidechain { bus: bus.clone(), settings },
            Self::Compressor(settings, None) => Effect::Compressor(settings),
            Self::Delay {
                beats,
                feedback,
                mix,
            } => {
                let seconds = beats * 60.0 / bpm;
                if !(0.001..=2.0).contains(&seconds) {
                    return Err(
                        "Track delay must be between 1 ms and 2 seconds at the current tempo"
                            .into(),
                    );
                }
                Effect::Delay {
                    seconds,
                    feedback,
                    mix,
                }
            }
            Self::Reverb {
                room_size,
                damping,
                mix,
            } => Effect::Reverb {
                room_size,
                damping,
                mix,
            },
        })
    }
}

#[derive(Clone)]
struct TrackState {
    instrument: ResolvedInstrument,
    note_length: f64,
    pitch: PitchScope,
    instruments: Rc<HashMap<String, ResolvedInstrument>>,
    pitches: Rc<HashMap<String, i32>>,
    tempo: f64,
    tuning: f64,
    gain: f64,
    values: Rc<HashMap<String, f64>>,
    effects: Rc<Vec<EffectDefinition>>,
    automation_route: Option<usize>,
    send: Option<String>,
}

struct Body<'a> {
    statements: &'a [TrackStatement],
    next: usize,
    remaining: usize,
}

struct Call<'a> {
    order: usize,
    at: f64,
    gate: f64,
    gain: f64,
    root_index: usize,
    name: Option<&'a str>,
    placement: Option<usize>,
    ancestry: Vec<&'a str>,
    bodies: Vec<Body<'a>>,
    state: TrackState,
    route: Option<(u32, Vec<Effect>)>,
}

impl PartialEq for Call<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for Call<'_> {}
impl PartialOrd for Call<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Call<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        moment(other.at)
            .total_cmp(&moment(self.at))
            .then_with(|| other.order.cmp(&self.order))
    }
}

struct Timeline<'a> {
    program: &'a Program,
    pending: BinaryHeap<Call<'a>>,
    definitions: HashMap<&'a str, &'a Statement>,
    effects: HashMap<String, EffectDefinition>,
    next_call: usize,
    next_route: u32,
    signal_buses: HashSet<String>,
    route_buffer_seconds: f64,
    reference_bpm: f64,
    reference_tuning: f64,
}

impl Call<'_> {
    fn enter(&self, ctx: &mut CompileCtx) {
        ctx.cursor = moment(self.at);
        ctx.current_track_name = self.name.map(str::to_owned);
        ctx.active_placement = self.placement;
        ctx.loop_depth = self.bodies.len().saturating_sub(1);
        ctx.current_instrument = self.state.instrument.clone();
        ctx.default_note_length = self.state.note_length;
        ctx.pitch = self.state.pitch;
        ctx.param_bindings.clone_from(&self.state.instruments);
        ctx.param_pitches.clone_from(&self.state.pitches);
        ctx.track_values.clone_from(&self.state.values);
        ctx.track_tempo = self.state.tempo;
        ctx.track_tuning = self.state.tuning;
        ctx.track_gain = self.state.gain;
    }

    fn save(&mut self, ctx: &CompileCtx) {
        self.state.instrument = ctx.current_instrument.clone();
        self.state.note_length = ctx.default_note_length;
        self.state.pitch = ctx.pitch;
    }

    fn beats(&self, beats: f64, reference_bpm: f64) -> Result<f64, String> {
        valid_duration(beats)?;
        let duration = beats * reference_bpm / self.state.tempo;
        valid_duration(duration)?;
        Ok(duration)
    }
}

pub(super) fn compile(ctx: &mut CompileCtx, program: &Program) -> Result<(), String> {
    let mut timeline = Timeline {
        program,
        pending: BinaryHeap::new(),
        definitions: program
            .statements
            .iter()
            .filter_map(|statement| match statement {
                Statement::TrackDef { name, .. } => Some((name.as_str(), statement)),
                _ => None,
            })
            .collect(),
        effects: HashMap::new(),
        next_call: 1,
        next_route: 0,
        signal_buses: HashSet::new(),
        route_buffer_seconds: 0.0,
        reference_bpm: 120.0,
        reference_tuning: 440.0,
    };
    ctx.song_values.extend([
        ("song.beatsPerMinute".into(), 120.0),
        ("song.tuningPitch".into(), 440.0),
        ("song.noteLength".into(), 1.0),
    ]);
    timeline.pending.push(Call {
        order: 0,
        at: 0.0,
        gate: f64::INFINITY,
        gain: 1.0,
        root_index: 0,
        name: None,
        placement: None,
        ancestry: Vec::new(),
        bodies: Vec::new(),
        route: None,
        state: TrackState {
            instrument: ctx.current_instrument.clone(),
            note_length: ctx.default_note_length,
            pitch: ctx.pitch,
            instruments: Rc::default(),
            pitches: Rc::default(),
            tempo: 120.0,
            tuning: 440.0,
            gain: 1.0,
            values: Rc::default(),
            effects: Rc::default(),
            automation_route: None,
            send: None,
        },
    });

    let mut root_end = 0.0;
    while let Some(mut call) = timeline.pending.pop() {
        let instant = moment(call.at);
        // A running call owns its launch-order turn at this instant. Only
        // waiting advances it past another ready call.
        loop {
            if !timeline.step(ctx, &mut call)? {
                if call.name.is_none() {
                    root_end = call.at;
                }
                break;
            }
            if moment(call.at) != instant {
                timeline.pending.push(call);
                break;
            }
        }
    }

    // Scheduling can interleave children with siblings. Each parent ID still
    // precedes its descendants, so a reverse pass extends the editor placements.
    if let Some(placements) = &mut ctx.placements {
        for index in (0..placements.len()).rev() {
            if let Some(parent) = placements[index].parent {
                placements[parent].end_beat =
                    placements[parent].end_beat.max(placements[index].end_beat);
            }
        }
    }
    ctx.cursor = 0.0;
    ctx.current_track_name = None;
    ctx.active_placement = None;
    ctx.loop_depth = 0;
    ctx.emit(EventKind::SetProperty {
        target: "song.beatsPerMinute".into(),
        value: timeline.reference_bpm.to_string(),
    })?;
    ctx.emit(EventKind::SetProperty {
        target: "song.tuningPitch".into(),
        value: timeline.reference_tuning.to_string(),
    })?;
    ctx.cursor = root_end;
    Ok(())
}

impl<'a> Timeline<'a> {
    fn trace(&self, ctx: &mut CompileCtx, call: &Call<'_>, span: (usize, usize),
        beat: f64, tempo: f64, tuning: f64, instrument: Option<usize>, generated: bool)
    {
        if ctx.placements.is_some() && span.0 != usize::MAX {
            ctx.source_timing.push(SourceTiming {
                span_start: span.0, span_end: span.1, placement: call.placement, beat,
                end: moment(call.at), tempo, tuning, instrument, generated,
            });
        }
    }

    fn step(&mut self, ctx: &mut CompileCtx, call: &mut Call<'a>) -> Result<bool, String> {
        ctx.max_cursor = ctx.max_cursor.max(call.at);
        if let (Some(id), Some(placements)) = (call.placement, &mut ctx.placements) {
            placements[id].end_beat = placements[id].end_beat.max(call.at);
        }
        if call.at >= call.gate {
            return Ok(false);
        }
        if call.name.is_none() {
            call.state.tempo = ctx.song_values["song.beatsPerMinute"];
            call.state.tuning = ctx.song_values["song.tuningPitch"];
            call.state.note_length = ctx.song_values["song.noteLength"];
            if let Some(instrument) = &ctx.song_instrument {
                call.state.instrument = instrument.clone();
            }
        }
        call.enter(ctx);
        let (beat, tempo, tuning, instrument) = (call.at, call.state.tempo, call.state.tuning, call.state.instrument.origin);
        if call.name.is_none() {
            let Some(statement) = self.program.statements.get(call.root_index) else {
                return Ok(false);
            };
            call.root_index += 1;
            match statement {
                Statement::Root(statement) => {
                    let start = ctx.events.len();
                    let cursor = ctx.cursor;
                    compile_track_statement(ctx, statement)?;
                    call.at += call.beats(ctx.cursor - cursor, self.reference_bpm)?;
                    self.resolve_notes(ctx, call, start)?;
                }
                Statement::Assignment {
                    target,
                    value,
                    span_start,
                    ..
                } => self.assign(ctx, call, target, value, *span_start)?,
                Statement::TrackCall {
                    name,
                    velocity,
                    play_duration,
                    args,
                    transpose,
                    step,
                    span_start,
                    span_end,
                    ..
                } if name != "library" => {
                    ctx.step()?;
                    self.launch(
                        ctx,
                        call,
                        name,
                        *velocity,
                        play_duration,
                        args,
                        transpose,
                        step,
                        [*span_start, *span_end],
                    )?;
                }
                Statement::ConstDecl { name, value, .. }
                    if matches!(value,
                    Expr::FunctionCall { function, .. } if matches!(function.as_str(), "Delay" | "Reverb" | "Compressor")) =>
                {
                    ctx.step()?;
                    if self.effects.contains_key(name)
                        || ctx.consts.contains_key(name)
                        || ctx.numbers.contains_key(name)
                        || ctx.pitches.contains_key(name)
                    {
                        return Err(format!("Duplicate constant '{name}'"));
                    }
                    let effect = self.effect(ctx, value)?;
                    self.effects.insert(name.clone(), effect);
                }
                Statement::ConstDecl { name, .. } if self.effects.contains_key(name) => {
                    return Err(format!("Duplicate constant '{name}'"));
                }
                _ => compile_statement(ctx, statement)?,
            }
            self.trace(ctx, call, statement.span(), beat, tempo, tuning, instrument, false);
            call.save(ctx);
            return Ok(true);
        }

        let Some(statement) = next_statement(ctx, &mut call.bodies)? else {
            return Ok(false);
        };
        ctx.loop_depth = call.bodies.len().saturating_sub(1);
        let generated = ctx.loop_depth > 0;
        match statement {
            TrackStatement::ForLoop {
                init,
                condition,
                update,
                body,
                ..
            } => {
                ctx.step()?;
                let remaining = loop_range(init, condition, update)?.len();
                if remaining != 0 && !body.is_empty() {
                    call.bodies.push(Body {
                        statements: body,
                        next: 0,
                        remaining,
                    });
                }
            }
            TrackStatement::Assignment {
                target,
                value,
                span_start,
                ..
            } => self.assign(ctx, call, target, value, *span_start)?,
            TrackStatement::TrackCall {
                name,
                velocity,
                play_duration,
                args,
                transpose,
                step,
                span_start,
                span_end,
                ..
            } => {
                ctx.step()?;
                self.launch(
                    ctx,
                    call,
                    name,
                    *velocity,
                    play_duration,
                    args,
                    transpose,
                    step,
                    [*span_start, *span_end],
                )?;
            }
            _ => {
                let start = ctx.events.len();
                let cursor = ctx.cursor;
                compile_track_statement(ctx, statement)?;
                call.at =
                    (call.at + call.beats(ctx.cursor - cursor, self.reference_bpm)?).min(call.gate);
                self.resolve_notes(ctx, call, start)?;
            }
        }
        self.trace(ctx, call, statement.span(), beat, tempo, tuning, instrument, generated);
        call.save(ctx);
        Ok(true)
    }

    fn assign(
        &mut self,
        ctx: &mut CompileCtx,
        call: &mut Call<'_>,
        target: &str,
        value: &Expr,
        span: usize,
    ) -> Result<(), String> {
        ctx.step()?;
        match target {
            "song.trackState" | "song.timing" => Err(format!(
                "Remove {target}. Songwalker uses isolated track state and explicit waits."
            )),
            property if property.starts_with("track.") && call.name.is_none() => Err(format!(
                "{property} requires a track function. Use song.* for song defaults."
            )),
            "song.solo" if call.name.is_none() => Ok(()),
            "song.solo" => Err("Use song.solo at the song level".into()),
            "song.return" if call.name.is_none() && moment(call.at) == 0.0 => {
                let Expr::ObjectLit(fields) = value else {
                    return Err("song.return needs { bus, gain, effects }".into());
                };
                let mut bus = None;
                let mut gain = None;
                let mut effects = None;
                for (name, value) in fields {
                    match name.as_str() {
                        "bus" if bus.is_none() => bus = Some(bus_name(value)?),
                        "gain" if gain.is_none() => gain = Some(number(ctx, "return gain", value, 0.0, 1.0)?),
                        "effects" if effects.is_none() => {
                            let Expr::Array(chain) = value else { return Err("Return effects need an array".into()); };
                            effects = Some(chain.iter().map(|effect| self.effect(ctx, effect)?.at_tempo(call.state.tempo))
                                .collect::<Result<Vec<_>, _>>()?);
                        }
                        _ => return Err(format!("Unknown or repeated return field '{name}'")),
                    }
                }
                ctx.emit(EventKind::EffectReturn {
                    bus: bus.ok_or("Return needs a named bus")?,
                    gain: gain.unwrap_or(0.25),
                    effects: effects.ok_or("Return needs an effects array")?,
                })
            }
            "song.return" => Err("Declare returns at beat zero at the song level".into()),
            "song.endMode" => compile_assignment(ctx, target, value, span),
            "song.instrument" => {
                ctx.song_instrument = Some(bind_instrument(ctx, value, || {
                    (format!("song.instrument:{span}"), None)
                })?);
                Ok(())
            }
            "song.noteLength" => {
                let length = numeric_value(ctx, value).ok_or("song.noteLength needs a duration")?;
                valid_duration(length)?;
                write(ctx, target, length)
            }
            "track.automation" => {
                let Expr::ObjectLit(properties) = value else {
                    return Err("track.automation needs an object of named curves".into());
                };
                if properties.is_empty() || properties.len() > 5
                    || call.state.automation_route == Some(call.order)
                {
                    return Err("Use one track.automation block per call with one to five curves.".into());
                }
                let mut used = HashSet::new();
                let mut curves = Vec::with_capacity(properties.len());
                for (name, points) in properties {
                    let parameter = TrackParameter::parse(name)
                        .ok_or_else(|| format!("Unknown automation target '{name}'"))?;
                    if !used.insert(parameter) {
                        return Err(format!("Duplicate automation target '{name}'"));
                    }
                    let Expr::Array(points) = points else {
                        return Err(format!("{name} needs an array of [beat, value] points"));
                    };
                    if points.len() > TrackCurve::MAX_POINTS {
                        return Err(format!("{name} exceeds the automation point limit"));
                    }
                    let points = points.iter().map(|point| {
                        let Expr::Array(pair) = point else { return None };
                        let [beat, value] = pair.as_slice() else { return None };
                        Some([numeric_value(ctx, beat)?, numeric_value(ctx, value)?])
                    }).collect::<Option<Vec<_>>>()
                        .ok_or_else(|| format!("{name} needs numeric [beat, value] points"))?;
                    let curve = TrackCurve { parameter, points };
                    if !curve.valid() {
                        return Err(format!("{name} needs increasing beats and values in range"));
                    }
                    curves.push(curve);
                }
                call.state.automation_route = Some(call.order);
                ctx.emit(EventKind::TrackAutomation { id: call.order, curves })
            }
            "track.send" => {
                if matches!(value, Expr::StringLit(name) if name.is_empty()) {
                    call.state.send = None;
                    return Ok(());
                }
                let name = bus_name(value)?;
                if self.signal_buses.insert(name.clone()) {
                    ctx.emit(EventKind::SignalBus { name: name.clone() })?;
                }
                call.state.send = Some(name);
                Ok(())
            }
            "track.effects" => {
                let Expr::Array(effects) = value else {
                    return Err("track.effects needs an array".into());
                };
                if effects.len() > MAX_EFFECTS_PER_ROUTE {
                    return Err("Effect chain is too long".into());
                }
                call.state.effects = Rc::new(effects
                    .iter()
                    .map(|effect| self.effect(ctx, effect))
                    .collect::<Result<_, _>>()?);
                call.route = None;
                Ok(())
            }
            "track.effects.push" => {
                if call.state.effects.len() >= MAX_EFFECTS_PER_ROUTE {
                    return Err("Effect chain is too long".into());
                }
                Rc::make_mut(&mut call.state.effects).push(self.effect(ctx, value)?);
                call.route = None;
                Ok(())
            }
            "track.beatsPerMinute" => {
                call.state.tempo = number(ctx, target, value, 6.0, 600.0)?;
                Ok(())
            }
            "track.tuningPitch" => {
                call.state.tuning = number(ctx, target, value, 100.0, 1000.0)?;
                Ok(())
            }
            "track.lookaheadSeconds" => {
                let value = number(ctx, target, value, 0.0, 5.0)?;
                Rc::make_mut(&mut call.state.values).insert(target.to_owned(), value);
                Ok(())
            }
            "track.cutoff" | "track.resonance" => {
                let value = number(ctx, target, value, 0.0, 127.0)?;
                Rc::make_mut(&mut call.state.values).insert(target.to_owned(), value);
                Ok(())
            }
            "track.gain" => {
                call.state.gain = number(ctx, target, value, 0.0, 1.0)?;
                Ok(())
            }
            "track.root" => {
                let root = require_pitch(ctx, value)?;
                ctx.pitch.forced = ctx.pitch.forced.map(|shift| shift + ctx.pitch.root - root);
                ctx.pitch.root = root;
                Ok(())
            }
            "track.transpose" => {
                ctx.pitch.local = require_pitch(ctx, value)? - ctx.pitch.root;
                Ok(())
            }
            "track.delayMix" | "track.delayBeats" | "track.delayFeedback" | "track.roomMix" => {
                Err("Use standalone effects in track.effects".into())
            }
            "track.a4Frequency" | "track.duration" => Err(format!("Unsupported property {target}")),
            "song.beatsPerMinute" => {
                if call.name.is_none() && call.at == 0.0 && self.next_call == 1 {
                    self.reference_bpm = number(ctx, target, value, 6.0, 600.0)?;
                }
                let bpm = number(ctx, target, value, 6.0, 600.0)?;
                if call.name.is_none() {
                    call.state.tempo = bpm;
                }
                write(ctx, "song.beatsPerMinute", bpm)
            }
            "song.tuningPitch" => {
                let hz = number(ctx, target, value, 100.0, 1000.0)?;
                if call.name.is_none() && call.at == 0.0 && self.next_call == 1 {
                    self.reference_tuning = hz;
                }
                if call.name.is_none() {
                    call.state.tuning = hz;
                }
                write(ctx, "song.tuningPitch", hz)
            }
            property if crate::package::mastering_bounds(property).is_some() => {
                let (min, max) = crate::package::mastering_bounds(property).unwrap();
                if call.name.is_some() || call.at != 0.0 {
                    return Err(format!("{property} must be set at the beginning of the song"));
                }
                let value = number(ctx, property, value, min, max)?;
                ctx.emit(EventKind::SetProperty { target: property.to_owned(), value: value.to_string() })
            }
            "song.catalog" => {
                let first = self.program.statements.iter().find(|s| !matches!(s, Statement::Comment(_)));
                if call.name.is_some() || call.at != 0.0
                    || !matches!(first, Some(Statement::Assignment { target, span_start, .. })
                        if target == "song.catalog" && *span_start == span) {
                    return Err("Use one leading song.catalog declaration at the start of the score".into());
                }
                let value = serde_json::to_string(&crate::metadata::catalog(value)?)
                    .map_err(|error| error.to_string())?;
                ctx.emit(EventKind::SetProperty { target: target.into(), value })
            }
            "song.title" | "song.artist" | "song.description" => {
                let value = crate::metadata::display_assignment(target, value)?;
                ctx.emit(EventKind::SetProperty { target: target.into(), value })
            }
            property if property.starts_with("song.") => {
                let value = if let Some((min, max)) = crate::package::song_value_bounds(property) {
                    number(ctx, property, value, min, max)?
                } else {
                    numeric_value(ctx, value)
                        .or_else(|| pitch_value(ctx, value).map(f64::from))
                        .filter(|n| n.is_finite())
                        .ok_or_else(|| format!("{property} needs a finite number or pitch"))?
                };
                write(ctx, property, value)
            }
            property
                if property.starts_with("track.")
                    && !matches!(property, "track.instrument" | "track.noteLength") =>
            {
                let value = numeric_value(ctx, value)
                    .or_else(|| pitch_value(ctx, value).map(f64::from))
                    .filter(|n| n.is_finite())
                    .ok_or_else(|| format!("{property} needs a finite number or pitch"))?;
                Rc::make_mut(&mut call.state.values).insert(property.to_owned(), value);
                Ok(())
            }
            _ => compile_assignment(ctx, target, value, span),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn launch(
        &mut self,
        ctx: &mut CompileCtx,
        parent: &mut Call<'a>,
        name: &str,
        velocity: Option<f64>,
        gate: &Option<DurationExpr>,
        arguments: &[Expr],
        target: &Option<Expr>,
        wait: &Option<DurationExpr>,
        source: [usize; 2],
    ) -> Result<(), String> {
        let Some(Statement::TrackDef {
            name,
            params,
            defaults,
            body,
            ..
        }) = self.definitions.get(name).copied()
        else {
            return Err(format!("Unknown track '{name}'"));
        };
        if parent.ancestry.len() >= MAX_TRACK_DEPTH || parent.ancestry.contains(&name.as_str()) {
            return Err(format!(
                "Track nesting or recursion exceeds the budget at '{name}'"
            ));
        }
        if arguments.len() > params.len() {
            return Err(format!(
                "Track '{name}' expects {} arguments, found {}",
                params.len(),
                arguments.len()
            ));
        }
        let volume = velocity.unwrap_or(127.0);
        if !(0.0..=127.0).contains(&volume) {
            return Err("Track velocity must be in 0..127".into());
        }
        let duration = |value: &DurationExpr| {
            parent.beats(
                duration_to_beats(value, parent.state.note_length),
                self.reference_bpm,
            )
        };
        let end = gate
            .as_ref()
            .map(duration)
            .transpose()?
            .map_or(parent.gate, |duration| {
                parent.gate.min(parent.at + duration)
            });
        let advance = wait.as_ref().map(duration).transpose()?.unwrap_or_default();
        let mut state = parent.state.clone();
        state.pitch = PitchScope {
            root: state.pitch.root,
            inherited: state.pitch.offset(),
            ..PitchScope::default()
        };
        // The leading root also supplies the default for a pitched call.
        for statement in body {
            match statement {
                TrackStatement::Assignment { target, value, .. } if target == "track.root" => {
                    state.pitch.root = require_pitch(ctx, value)?;
                    break;
                }
                TrackStatement::Assignment { .. } | TrackStatement::Comment(_) => {}
                _ => break,
            }
        }
        state.pitch.forced = target
            .as_ref()
            .map(|target| require_pitch(ctx, target).map(|pitch| pitch - state.pitch.root))
            .transpose()?;
        for (index, param) in params.iter().enumerate() {
            let instruments = Rc::make_mut(&mut state.instruments);
            let pitches = Rc::make_mut(&mut state.pitches);
            instruments.remove(param);
            pitches.remove(param);
            if let Some(argument) = arguments.get(index) {
                if let Some(pitch) = pitch_value(ctx, argument) {
                    pitches.insert(param.clone(), checked_pitch(pitch)?);
                } else {
                    let instrument = bind_instrument(ctx, argument, || {
                        (format!("argument:{}:{index}", source[0]), None)
                    })?;
                    instruments.insert(param.clone(), instrument);
                }
            } else {
                let default = defaults
                    .iter()
                    .find(|(name, _)| name == param)
                    .map(|(_, value)| value)
                    .ok_or_else(|| format!("Track '{name}' is missing argument '{param}'"))?;
                pitches.insert(
                    param.clone(),
                    pitch_for_call_default(ctx, default, state.pitch.root)?,
                );
            }
        }
        let placement = ctx.placements.as_mut().map(|placements| {
            let id = placements.len();
            placements.push(EditorPlacement {
                track: name.clone(),
                source_start: source[0],
                source_end: source[1],
                beat: parent.at,
                end_beat: parent.at,
                parent: parent.placement,
                generated: ctx.loop_depth > 0,
                pitch_shift: (state.pitch.offset() != 0).then_some(state.pitch.offset()),
            });
            id
        });
        let mut ancestry = parent.ancestry.clone();
        ancestry.push(name);
        self.pending.push(Call {
            order: self.next_call,
            at: parent.at,
            gate: end,
            gain: parent.gain * volume / 127.0,
            root_index: 0,
            name: Some(name),
            placement,
            ancestry,
            route: None,
            state,
            bodies: vec![Body {
                statements: body,
                next: 0,
                remaining: 1,
            }],
        });
        self.next_call += 1;
        parent.at = (parent.at + advance).min(parent.gate);
        Ok(())
    }

    fn effect(&self, ctx: &CompileCtx, expression: &Expr) -> Result<EffectDefinition, String> {
        if let Expr::Identifier(name) = expression {
            return self
                .effects
                .get(name)
                .cloned()
                .ok_or_else(|| format!("Unknown effect '{name}'"));
        }
        let Expr::FunctionCall { function, args } = expression else {
            return Err("Expected an effect definition".into());
        };
        let properties = match args.as_slice() {
            [] => &[][..],
            [Expr::ObjectLit(properties)] => properties.as_slice(),
            _ => return Err(format!("{function} expects one settings object")),
        };
        let mut fields = HashMap::new();
        for (name, value) in properties {
            if fields.insert(name.as_str(), value).is_some() {
                return Err(format!("Duplicate effect setting '{name}'"));
            }
        }
        let sidechain = if function == "Compressor" {
            fields.remove("sidechain").map(bus_name).transpose()?
        } else { None };
        let mut field = |key, default, low, high| {
            fields
                .remove(key)
                .map_or(Ok(default), |value| number(ctx, key, value, low, high))
        };
        let effect = match function.as_str() {
            "Compressor" => EffectDefinition::Compressor(crate::dsp::compressor::CompressorSettings {
                threshold: field("threshold", -18.0, -60.0, 0.0)?,
                ratio: field("ratio", 2.0, 1.0, 20.0)?,
                knee: field("knee", 6.0, 0.0, 24.0)?,
                attack: field("attack", 0.015, 0.0001, 1.0)?,
                release: field("release", 0.12, 0.001, 5.0)?,
                makeup_gain: field("makeupGain", 0.0, -24.0, 24.0)?,
            }, sidechain),
            "Delay" => EffectDefinition::Delay {
                beats: field("beats", 0.5, 0.03125, 4.0)?,
                feedback: field("feedback", 0.25, 0.0, 0.85)?,
                mix: field("mix", 0.2, 0.0, 1.0)?,
            },
            "Reverb" => EffectDefinition::Reverb {
                room_size: field("roomSize", 0.5, 0.0, 1.0)?,
                damping: field("damping", 0.5, 0.0, 1.0)?,
                mix: field("mix", 0.2, 0.0, 1.0)?,
            },
            _ => return Err(format!("Unknown effect '{function}'")),
        };
        if let Some(key) = fields.keys().min() {
            return Err(format!("Unknown {function} setting '{key}'"));
        }
        Ok(effect)
    }

    fn resolve_notes(
        &mut self,
        ctx: &mut CompileCtx,
        call: &mut Call<'_>,
        start: usize,
    ) -> Result<(), String> {
        if start == ctx.events.len() {
            return Ok(());
        }
        let effects = call
            .state
            .effects
            .iter()
            .map(|item| item.at_tempo(call.state.tempo))
            .collect::<Result<Vec<_>, _>>()?;
        if !effects.is_empty()
            && call
                .route
                .as_ref()
                .is_none_or(|(_, prior)| *prior != effects)
        {
            self.route_buffer_seconds += effects.iter().map(Effect::buffer_seconds).sum::<f64>();
            if self.next_route as usize >= MAX_EFFECT_ROUTES
                || self.route_buffer_seconds > MAX_ROUTE_BUFFER_SECONDS
            {
                return Err("Song exceeds its effect route budget".into());
            }
            let id = self.next_route;
            self.next_route += 1;
            let at = ctx.events[start].event.time;
            ctx.events.insert(
                start,
                LocatedEvent {
                    origin: EditorOrigin::default(),
                    event: Event {
                        time: at,
                        track_name: ctx.current_track_name.clone(),
                        kind: EventKind::EffectRoute {
                            id,
                            effects: effects.clone(),
                        },
                    },
                },
            );
            call.route = Some((id, effects));
        }
        for located in &mut ctx.events[start..] {
            let event = &mut located.event;
            if let EventKind::Note {
                gate,
                velocity,
                state,
                instrument,
                ..
            } = &mut event.kind
            {
                if let Some(cue) = &mut instrument.voice_cue { cue.call = call.order; }
                if instrument.glide.is_some() || instrument.preset_ref.is_some() {
                    instrument.glide_group = located.origin.instrument.map(|id| [call.order, id]);
                }
                if let Some(cutoff) = call.state.values.get("track.cutoff").copied() {
                    instrument.cutoff = Some(cutoff);
                }
                if let Some(resonance) = call.state.values.get("track.resonance").copied() {
                    instrument.resonance = Some(resonance);
                }
                *gate = call
                    .beats(*gate, self.reference_bpm)?
                    .min((call.gate - event.time).max(0.0));
                *velocity *= call.gain;
                *state = Some(NoteState {
                    tuning_pitch: call.state.tuning,
                    beats_per_minute: call.state.tempo,
                    gain: call.state.gain,
                    effect_route: call.route.as_ref().map(|(id, _)| *id),
                    automation_route: call.state.automation_route,
                    send: call.state.send.clone(),
                });
                if let (Some(id), Some(placements)) = (call.placement, &mut ctx.placements) {
                    placements[id].end_beat = placements[id].end_beat.max(event.time + *gate);
                }
            }
        }
        Ok(())
    }
}

fn bus_name(expr: &Expr) -> Result<String, String> {
    let Expr::StringLit(name) = expr else { return Err("Use a quoted signal bus name".into()); };
    if !crate::package::valid_bus_name(name) { return Err(format!("Invalid signal bus name '{name}'")); }
    Ok(name.clone())
}

fn next_statement<'a>(
    ctx: &mut CompileCtx,
    bodies: &mut Vec<Body<'a>>,
) -> Result<Option<&'a TrackStatement>, String> {
    while let Some(body) = bodies.last_mut() {
        if let Some(statement) = body.statements.get(body.next) {
            body.next += 1;
            return Ok(Some(statement));
        }
        if body.remaining == 1 {
            bodies.pop();
        } else {
            ctx.step()?;
            body.remaining -= 1;
            body.next = 0;
        }
    }
    Ok(None)
}

fn number(
    ctx: &CompileCtx,
    property: &str,
    value: &Expr,
    min: f64,
    max: f64,
) -> Result<f64, String> {
    numeric_value(ctx, value)
        .filter(|v| (min..=max).contains(v))
        .ok_or_else(|| format!("{property} needs a number in {min}..={max}"))
}

fn write(ctx: &mut CompileCtx, property: &str, value: f64) -> Result<(), String> {
    ctx.song_values.insert(property.to_owned(), value);
    ctx.emit(EventKind::SongWrite {
        property: property.to_owned(),
        value,
    })
}

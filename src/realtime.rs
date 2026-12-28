//! Host-driven song selection and block playback over the standard score renderer.

use std::{borrow::Cow, collections::HashMap};

use wasm_bindgen::prelude::*;

use crate::{
    ast::{Program, StateValue, Statement, WhenAction, WhenCondition, WhenRule, WhenValue},
    compiler::{self, EventList},
    dsp::engine::{AudioEngine, RenderCursor},
};

const MAX_STATE_BYTES: usize = 64 * 1024;
const MAX_WASM_BLOCK_FRAMES: usize = 4096;
type StateSnapshot = HashMap<String, Option<StateValue>>;

struct ActiveSong {
    id: String,
    cursor: RenderCursor,
}

/// A host-owned transport. State updates and source registration run between audio blocks.
pub struct RealtimeSession {
    engine: AudioEngine,
    songs: HashMap<String, EventList>,
    active: Option<ActiveSong>,
    state: StateSnapshot,
    rules: Vec<WhenRule>,
    matched_rule: bool,
    last_target: Option<String>,
}

impl RealtimeSession {
    /// A source with callbacks waits for a matching state. A plain score starts as `default`.
    pub fn new(engine: AudioEngine, source: &str) -> Result<Self, String> {
        let Program { statements } = crate::parse(source).map_err(|error| error.to_string())?;
        let mut score_statements = Vec::new();
        let mut rules = Vec::new();
        for statement in statements {
            match statement {
                Statement::When { rule, .. } => rules.push(rule),
                Statement::Comment(_) => {}
                score => score_statements.push(score),
            }
        }
        let mut session = Self {
            engine,
            songs: HashMap::new(),
            active: None,
            state: HashMap::new(),
            rules,
            matched_rule: false,
            last_target: None,
        };
        if !score_statements.is_empty() {
            let score = compiler::compile(&Program {
                statements: score_statements,
            })?;
            session.register_score("default", score)?;
            if session.rules.is_empty() {
                session.play_song("default");
            }
        }
        Ok(session)
    }

    /// Preload a finite song under a host-provided ID.
    pub fn load_song(&mut self, id: &str, source: &str) -> Result<(), String> {
        let program = crate::parse(source).map_err(|error| error.to_string())?;
        self.register_score(id, compiler::compile(&program)?)
    }

    fn register_score(&mut self, id: &str, score: EventList) -> Result<(), String> {
        if let Some(missing) = crate::package::preset_names(&score)
            .into_iter()
            .find(|name| !self.engine.has_preset(name))
        {
            return Err(format!("Preset '{missing}' is not loaded"));
        }
        self.songs.insert(id.to_owned(), score);
        Ok(())
    }

    /// Explicitly start a registered song from frame zero.
    pub fn play_song(&mut self, id: &str) -> bool {
        let Some(active) = self.prepare_switch(id) else {
            return false;
        };
        self.active = Some(active);
        true
    }

    /// Use the latest snapshot's song ID as a host fallback when no rule matched.
    pub fn play_song_if_changed(&mut self, key: &str) -> bool {
        if self.matched_rule {
            return false;
        }
        let next = self
            .state
            .get(key)
            .and_then(Option::as_ref)
            .and_then(|value| self.prepare_if_changed(value));
        if let Some(next) = next {
            self.active = Some(next);
            return true;
        }
        false
    }

    fn prepare_switch(&self, id: &str) -> Option<ActiveSong> {
        let score = self.songs.get(id)?;
        Some(ActiveSong {
            id: id.to_owned(),
            cursor: self.engine.render_cursor(score),
        })
    }

    fn prepare_if_changed(&self, value: &StateValue) -> Option<ActiveSong> {
        let id = song_id(value)?;
        if self.active_song() == Some(id.as_ref()) {
            return None;
        }
        self.prepare_switch(&id)
    }

    /// Apply one complete JSON snapshot. The first matching rule controls the upcoming block.
    pub fn set_state(&mut self, json: &str) -> Result<(), String> {
        if json.len() > MAX_STATE_BYTES {
            return Err("Songwalker state snapshot exceeds 64 KiB".into());
        }
        let state: StateSnapshot = serde_json::from_str(json)
            .map_err(|error| format!("Invalid Songwalker state snapshot: {error}"))?;
        let action = self
            .rules
            .iter()
            .find(|rule| condition_matches(&rule.condition, &state, &self.state))
            .map(|rule| &rule.action);
        self.matched_rule = action.is_some();
        let target = match action {
            Some(WhenAction::PlaySong(value)) => resolve(value, &state).and_then(song_id),
            _ => None,
        };
        if target.as_deref() != self.last_target.as_deref() {
            self.last_target = target
                .map(Cow::into_owned)
                .filter(|id| self.active_song() == Some(id.as_str()) || self.play_song(id));
        }
        self.state = state;
        Ok(())
    }

    pub fn active_song(&self) -> Option<&str> {
        self.active.as_ref().map(|song| song.id.as_str())
    }

    pub fn position(&self) -> usize {
        self.active
            .as_ref()
            .map_or(0, |song| song.cursor.position())
    }

    pub fn output_length(&self) -> usize {
        self.active
            .as_ref()
            .map_or(0, |song| song.cursor.position() + song.cursor.remaining())
    }

    pub fn seek(&mut self, frame: usize) {
        if let Some(song) = &mut self.active {
            song.cursor.seek(frame);
        }
    }

    /// A session waiting for its first match can still start, so it is not finished.
    pub fn is_finished(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|song| song.cursor.remaining() == 0)
    }

    /// Fill the complete mono buffer. Silence before activation or after the score
    /// ends does not advance the score's clock.
    pub fn process_block(&mut self, output: &mut [f64]) {
        let rendered = self
            .active
            .as_mut()
            .map_or(0, |song| song.cursor.render_into(output));
        output[rendered..].fill(0.0);
    }
}

fn resolve<'a>(value: &'a WhenValue, state: &'a StateSnapshot) -> Option<&'a StateValue> {
    match value {
        WhenValue::Literal(value) => Some(value),
        WhenValue::StateKey(key) => state.get(key).and_then(Option::as_ref),
    }
}

fn song_id(value: &StateValue) -> Option<Cow<'_, str>> {
    match value {
        StateValue::Text(text) => Some(Cow::Borrowed(text)),
        StateValue::Number(number) => Some(Cow::Owned(number.to_string())),
        StateValue::Bool(_) => None,
    }
}

fn condition_matches(
    condition: &WhenCondition,
    state: &StateSnapshot,
    previous: &StateSnapshot,
) -> bool {
    let key = match condition {
        WhenCondition::Equals { key, .. }
        | WhenCondition::Changed { key }
        | WhenCondition::In { key, .. } => key,
    };
    let Some(current) = state.get(key).and_then(Option::as_ref) else {
        return false;
    };
    match condition {
        WhenCondition::Equals { value, .. } => resolve(value, state) == Some(current),
        WhenCondition::Changed { .. } => previous
            .get(key)
            .and_then(Option::as_ref)
            .is_some_and(|value| value != current),
        WhenCondition::In { values, .. } => values
            .iter()
            .any(|value| resolve(value, state) == Some(current)),
    }
}

/// Browser binding for the same transport used by native hosts.
#[wasm_bindgen(js_name = RealtimeSession)]
pub struct WasmRealtimeSession(RealtimeSession);

#[wasm_bindgen(js_class = RealtimeSession)]
impl WasmRealtimeSession {
    #[wasm_bindgen(constructor)]
    pub fn new(source: &str, sample_rate: u32, presets_json: &str) -> Result<Self, JsValue> {
        let presets = if presets_json.is_empty() {
            "[]"
        } else {
            presets_json
        };
        let engine = crate::registered_engine(sample_rate, presets, &[])?;
        RealtimeSession::new(engine, source)
            .map(Self)
            .map_err(|error| JsValue::from_str(&error))
    }

    #[wasm_bindgen(js_name = loadSong)]
    pub fn load_song(&mut self, id: &str, source: &str) -> Result<(), JsValue> {
        self.0
            .load_song(id, source)
            .map_err(|error| JsValue::from_str(&error))
    }

    #[wasm_bindgen(js_name = playSong)]
    pub fn play_song(&mut self, id: &str) -> bool {
        self.0.play_song(id)
    }

    #[wasm_bindgen(js_name = playSongIfChanged)]
    pub fn play_song_if_changed(&mut self, key: &str) -> bool {
        self.0.play_song_if_changed(key)
    }

    #[wasm_bindgen(js_name = setState)]
    pub fn set_state(&mut self, json: &str) -> Result<(), JsValue> {
        self.0
            .set_state(json)
            .map_err(|error| JsValue::from_str(&error))
    }

    #[wasm_bindgen(js_name = processBlock)]
    pub fn process_block(&mut self, frames: usize) -> Vec<f32> {
        let count = frames.min(MAX_WASM_BLOCK_FRAMES);
        let mut output = [0.0; MAX_WASM_BLOCK_FRAMES];
        self.0.process_block(&mut output[..count]);
        output[..count]
            .iter()
            .map(|&sample| sample as f32)
            .collect()
    }

    #[wasm_bindgen(js_name = activeSong)]
    pub fn active_song(&self) -> Option<String> {
        self.0.active_song().map(str::to_owned)
    }

    pub fn position(&self) -> usize {
        self.0.position()
    }

    pub fn seek(&mut self, frame: usize) {
        self.0.seek(frame);
    }

    #[wasm_bindgen(js_name = isFinished)]
    pub fn is_finished(&self) -> bool {
        self.0.is_finished()
    }

    #[wasm_bindgen(js_name = outputLength)]
    pub fn output_length(&self) -> usize {
        self.0.output_length()
    }
}

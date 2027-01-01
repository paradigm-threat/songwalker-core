//! The shared preset graph, control projection, and atomic rack edits.
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use wasm_bindgen::prelude::*;

const MAX_DEPTH: usize = 3;
const MAX_NODES: usize = 128;
const MAX_JSON_BYTES: usize = 2 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum Edit {
    Set {
        node: String,
        parameter: String,
        value: Value,
    },
    Move {
        parent: String,
        node: String,
        to: usize,
    },
    Remove {
        parent: String,
        node: String,
        #[serde(default)]
        remove_controls: bool,
    },
    Insert {
        parent: String,
        index: usize,
        device: Value,
    },
    MapMidi {
        node: String,
        parameter: String,
        control: Option<MidiControl>,
    },
    Wrap {
        node: String,
        mode: String,
    },
}

#[derive(Deserialize, serde::Serialize, PartialEq)]
struct MidiControl {
    channel: u8,
    kind: MidiKind,
    number: u8,
}

#[derive(Deserialize, serde::Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum MidiKind {
    Cc,
    Bend,
    Pressure,
    Poly,
}

impl MidiControl {
    fn valid(&self) -> bool {
        self.channel < 16
            && match self.kind {
                MidiKind::Cc => self.number < 120 && self.number != 64,
                MidiKind::Poly => self.number < 128,
                MidiKind::Bend | MidiKind::Pressure => self.number == 0,
            }
    }
}

fn automatable(node: &Value, parameter: &str) -> bool {
    node["type"] == "oscillator"
        && (parameter == "mixer"
            || parameter == "lowpass"
                && node
                    .pointer("/config/lowpass")
                    .is_some_and(Value::is_number))
}

fn children(node: &Value) -> &[Value] {
    node["children"].as_array().map_or(&[], Vec::as_slice)
}

fn for_each_node(node: &Value, visit: &mut impl FnMut(&Value)) {
    visit(node);
    for child in children(node) {
        for_each_node(child, visit);
    }
}

fn find_node_mut<'a>(node: &'a mut Value, id: &str) -> Option<&'a mut Value> {
    if node["nodeId"].as_str() == Some(id) {
        return Some(node);
    }
    node.get_mut("children")?
        .as_array_mut()?
        .iter_mut()
        .find_map(|child| find_node_mut(child, id))
}

fn unique_id(used: &mut HashSet<String>) -> String {
    let mut index = used.len() + 1;
    loop {
        let id = format!("node-{index}");
        if used.insert(id.clone()) {
            return id;
        }
        index += 1;
    }
}

pub(crate) fn valid_node_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 96
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
}

fn collect_ids(root: &Value) -> Result<HashSet<String>, String> {
    let mut ids = HashSet::new();
    let mut invalid = false;
    for_each_node(root, &mut |node| {
        if let Some(value) = node.get("nodeId") {
            let Some(id) = value.as_str() else {
                invalid = true;
                return;
            };
            if !valid_node_id(id) || !ids.insert(id.to_owned()) {
                invalid = true;
            }
        }
    });
    if invalid {
        Err("The preset contains invalid or repeated device IDs.".into())
    } else {
        Ok(ids)
    }
}

fn assign_ids(
    node: &mut Value,
    used: &mut HashSet<String>,
    depth: usize,
    nodes: &mut usize,
) -> Result<(), String> {
    *nodes += 1;
    if depth > MAX_DEPTH || *nodes > MAX_NODES {
        return Err("The preset graph exceeds the editor size limit.".into());
    }
    let object = node
        .as_object_mut()
        .ok_or("A preset device must be an object.")?;
    if !object.contains_key("nodeId") {
        object.insert("nodeId".into(), json!(unique_id(used)));
    }
    if let Some(items) = object.get_mut("children") {
        for child in items.as_array_mut().ok_or("Invalid group children.")? {
            assign_ids(child, used, depth + 1, nodes)?;
        }
    }
    Ok(())
}

fn open(source: &str) -> Result<Value, String> {
    if source.len() > MAX_JSON_BYTES {
        return Err("The preset definition is too large.".into());
    }
    let mut preset: Value = serde_json::from_str(source).map_err(|_| "Invalid preset JSON.")?;
    let object = preset
        .as_object_mut()
        .ok_or("A preset definition must be an object.")?;
    if !object.contains_key("node") {
        let legacy = object
            .remove("graph")
            .ok_or("The preset has no device graph.")?;
        object.insert("node".into(), legacy);
    } else if let Some(legacy) = object.remove("graph") {
        if object.get("node") != Some(&legacy) {
            return Err("The preset contains two different graphs.".into());
        }
    }
    object
        .entry("rack")
        .or_insert_with(|| json!({"version":1,"quickControls":[]}));
    if preset["rack"]["version"].as_u64() != Some(1) {
        return Err("This preset uses a newer control layout.".into());
    }
    let mut ids = collect_ids(&preset["node"])?;
    assign_ids(&mut preset["node"], &mut ids, 0, &mut 0)?;
    validate(&preset)?;
    Ok(preset)
}

pub const DEVICE_TYPES: &[&str] = &[
    "oscillator",
    "sampler",
    "kit",
    "voice",
    "chip",
    "layer",
    "split",
    "chain",
    "reverb",
    "delay",
    "chorus",
    "eq",
    "compressor",
    "filter",
    "sidechain",
];

fn is_effect(node: &Value) -> bool {
    node["type"] == "effect"
}

fn graph_mode(node: &Value) -> Option<&str> {
    if node["type"] != "composite" {
        return None;
    }
    node["mode"].as_str()
}

fn range(value: &Value, min: f64, max: f64) -> bool {
    value
        .as_f64()
        .is_some_and(|value| (min..=max).contains(&value))
}

fn split_points(node: &Value) -> Option<&Vec<Value>> {
    node.pointer("/config/splitPoints")
        .or_else(|| node.get("splitPoints"))?
        .as_array()
}

fn mix_levels(node: &Value) -> Option<&Vec<Value>> {
    node.pointer("/config/mixLevels")
        .or_else(|| node.get("mixLevels"))?
        .as_array()
}

fn validate_node(node: &Value, depth: usize, count: &mut usize) -> Result<(), String> {
    *count += 1;
    if depth > MAX_DEPTH || *count > MAX_NODES {
        return Err("The preset graph exceeds the editor size limit.".into());
    }
    let kind = node["type"]
        .as_str()
        .ok_or("A preset device has no type.")?;
    if kind == "composite" {
        let items = children(node);
        if items.is_empty() || items.len() > 8 {
            return Err("A group needs between 1 and 8 devices.".into());
        }
        match node["mode"].as_str() {
            Some("chain")
                if is_effect(&items[0]) || items.iter().skip(1).any(|child| !is_effect(child)) =>
            {
                return Err("A chain starts with one instrument, followed by effects.".into())
            }
            Some("split" | "layer") if items.iter().any(is_effect) => {
                return Err("Put effects in a chain with the instrument they process.".into())
            }
            Some("chain") => {
                chain_effects(&json!(&items[1..]))?;
            }
            Some("split" | "layer") => {}
            _ => return Err("Unknown preset group routing.".into()),
        }
        if let Some(points) = split_points(node) {
            if points.len() + 1 != items.len()
                || points
                    .iter()
                    .any(|point| !point.as_u64().is_some_and(|n| (1..=127).contains(&n)))
                || points
                    .windows(2)
                    .any(|pair| pair[0].as_u64() >= pair[1].as_u64())
            {
                return Err("Key splits must be distinct MIDI notes in ascending order.".into());
            }
        }
        if let Some(mix) = mix_levels(node) {
            if mix.len() != items.len() || mix.iter().any(|value| !range(value, 0.0, 1.0)) {
                return Err("Set one valid mix level per layer.".into());
            }
        }
        for child in items {
            validate_node(child, depth + 1, count)?;
        }
    } else {
        if node.get("children").is_some() {
            return Err("Only a group can contain child devices.".into());
        }
        if matches!(kind, "sampler" | "kit") {
            let zones = node
                .pointer("/config/zones")
                .and_then(Value::as_array)
                .ok_or("The sampler has no zones.")?;
            if zones.is_empty() || zones.len() > 128 {
                return Err("A sampler needs between 1 and 128 zones.".into());
            }
            for zone in zones {
                for key in ["keyRange", "velocityRange"] {
                    if let Some(interval) = zone.get(key) {
                        let (low, high) = (interval["low"].as_u64(), interval["high"].as_u64());
                        if !matches!((low, high), (Some(a), Some(b)) if a <= b && b <= 127) {
                            return Err("Set the start of the zone at or below its end.".into());
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn validate(preset: &Value) -> Result<(), String> {
    collect_ids(&preset["node"])?;
    if is_effect(&preset["node"]) {
        return Err("The preset needs a sound source.".into());
    }
    validate_node(&preset["node"], 0, &mut 0)?;
    for key in ["quickControls", "mappings"] {
        if let Some(values) = preset["rack"].get(key) {
            let items = values
                .as_array()
                .ok_or("Preset control assignments must be a list.")?;
            if items.len() > MAX_NODES {
                return Err("Too many preset control assignments.".into());
            }
            if items
                .iter()
                .any(|item| !item["nodeId"].is_string() || !item["parameter"].is_string())
            {
                return Err(
                    "Each preset control assignment needs a device and a parameter.".into(),
                );
            }
        }
    }
    Ok(())
}

fn known_field(
    id: &str,
    label: &str,
    min: f64,
    max: f64,
    default: f64,
    unit: &str,
    step: f64,
) -> Value {
    json!({"id":id,"label":label,"control":"number","min":min,"max":max,"default":default,"unit":unit,"step":step})
}

fn oscillator_fields() -> Vec<Value> {
    let mut schema = crate::instrument_editor::editor_schema("oscillator").unwrap();
    let mut fields = schema["fields"]
        .take()
        .as_array()
        .cloned()
        .unwrap_or_default();
    for field in &mut fields {
        let id = field["id"].as_str().unwrap();
        let path = match id {
            "type" => "/config/waveform".into(),
            "attack" | "decay" | "sustain" | "release" => format!("/config/envelope/{id}"),
            "tremoloRate" => "/config/tremolo_rate".into(),
            "tremoloDepth" => "/config/tremolo_depth".into(),
            _ => format!("/config/{id}"),
        };
        field["path"] = json!(path);
    }
    fields.extend([
        known_field("glide", "Glide", 0., 2., 0., "s", 0.001),
        known_field("unison_detune", "Unison detune", 0., 50., 0., "cents", 0.1),
        known_field(
            "mod_wheel_cutoff",
            "Mod wheel cutoff",
            0.,
            127.,
            0.,
            "",
            0.1,
        ),
        known_field("vibrato_depth", "Vibrato depth", 0., 100., 0., "cents", 0.1),
        known_field(
            "filter_motion",
            "Filter motion",
            0.,
            2.,
            0.,
            "octaves",
            0.01,
        ),
    ]);
    fields
}

fn fields(node: &Value) -> Vec<Value> {
    let kind = node["type"].as_str().unwrap_or("");
    let mut fields = match kind {
        "oscillator" => oscillator_fields()
            .into_iter()
            .filter(|field| {
                node["config"]["waveform"] == "additive"
                    || !matches!(field["id"].as_str(), Some("partials" | "brightness"))
            })
            .collect(),
        "voice" | "chip" => crate::instrument_editor::editor_schema(kind)
            .ok()
            .and_then(|schema| schema["fields"].as_array().cloned())
            .unwrap_or_default(),
        "effect" => match node["effectType"].as_str() {
            Some("delay") => vec![
                known_field("seconds", "Time", 0.001, 2.0, 0.25, "s", 0.001),
                known_field("feedback", "Feedback", 0.0, 0.85, 0.35, "", 0.01),
                known_field("mix", "Mix", 0.0, 1.0, 0.25, "", 0.01),
            ],
            Some("reverb") => vec![
                known_field("room_size", "Room size", 0.0, 1.0, 0.5, "", 0.01),
                known_field("damping", "Damping", 0.0, 1.0, 0.5, "", 0.01),
                known_field("mix", "Mix", 0.0, 1.0, 0.25, "", 0.01),
            ],
            _ => node["config"]
                .as_object()
                .or_else(|| node["params"].as_object())
                .map_or_else(Vec::new, |config| {
                    config
                        .iter()
                        .filter_map(|(id, value)| {
                            if !id
                                .bytes()
                                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                            {
                                return None;
                            }
                            let default = value.as_f64()?;
                            Some(known_field(
                                id,
                                id,
                                default.min(-1_000_000.0),
                                default.max(1_000_000.0),
                                default,
                                "",
                                0.01,
                            ))
                        })
                        .collect()
                }),
        },
        "sampler" | "kit" => {
            let zones = node["config"]["zones"]
                .as_array()
                .map_or(&[][..], Vec::as_slice);
            zones
                .iter()
                .enumerate()
                .flat_map(|(i, _)| {
                    let mut result = Vec::new();
                    for (id, name, path, min, max, default, step) in [
                        ("low", "First MIDI note", "keyRange/low", 0., 127., 0., 1.),
                        (
                            "high",
                            "Last MIDI note",
                            "keyRange/high",
                            0.,
                            127.,
                            127.,
                            1.,
                        ),
                        (
                            "root",
                            "Root MIDI note",
                            "pitch/rootNote",
                            0.,
                            127.,
                            60.,
                            1.,
                        ),
                        (
                            "cents",
                            "Recorded offset",
                            "pitch/fineTuneCents",
                            -1200.,
                            1200.,
                            0.,
                            0.01,
                        ),
                    ] {
                        let mut field = known_field(
                            &format!("zone-{i}-{id}"),
                            name,
                            min,
                            max,
                            default,
                            if id == "cents" { "cents" } else { "" },
                            step,
                        );
                        field["path"] = json!(format!("/config/zones/{i}/{path}"));
                        field["group"] = json!(format!("Zone {}", i + 1));
                        result.push(field);
                    }
                    result
                })
                .collect()
        }
        "composite" if graph_mode(node) == Some("split") => split_points(node)
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(i, point)| {
                let mut field = known_field(
                    &format!("split-{i}"),
                    &format!("Split {}", i + 1),
                    1.,
                    127.,
                    point.as_f64().unwrap_or(60.),
                    "",
                    1.,
                );
                field["path"] = json!(if node.pointer("/config/splitPoints").is_some() {
                    format!("/config/splitPoints/{i}")
                } else {
                    format!("/splitPoints/{i}")
                });
                field
            })
            .collect(),
        "composite" if graph_mode(node) == Some("layer") => children(node)
            .iter()
            .enumerate()
            .map(|(i, child)| {
                let mut field = known_field(
                    &format!("mix-{}", child["nodeId"].as_str().unwrap()),
                    &format!("Layer {} mix", i + 1),
                    0.,
                    1.,
                    1.,
                    "",
                    0.01,
                );
                field["value"] = mix_levels(node)
                    .and_then(|levels| levels.get(i))
                    .cloned()
                    .unwrap_or(json!(1));
                field
            })
            .collect(),
        _ => Vec::new(),
    };
    for field in &mut fields {
        if field["id"].as_str().is_some_and(|id| automatable(node, id)) {
            field["automatable"] = json!(true);
        }
        if field["path"].is_null() && field["value"].is_null() {
            let key = if kind == "effect" && node["config"].is_null() && node["params"].is_object()
            {
                "params"
            } else {
                "config"
            };
            field["path"] = json!(format!("/{key}/{}", field["id"].as_str().unwrap()));
        }
        if field["value"].is_null() {
            field["value"] = node
                .pointer(field["path"].as_str().unwrap())
                .cloned()
                .unwrap_or_else(|| field["default"].clone());
        }
    }
    fields
}

fn set_pointer(value: &mut Value, path: &str, replacement: Value) -> Result<(), String> {
    let mut parts = path.trim_start_matches('/').split('/').peekable();
    let mut value = value;
    while let Some(key) = parts.next() {
        if value.is_array() {
            let index = key.parse::<usize>().map_err(|_| "Invalid device field.")?;
            value = value
                .get_mut(index)
                .ok_or("The device field no longer exists.")?;
        } else {
            if value.is_null() {
                *value = json!({});
            }
            value = value
                .as_object_mut()
                .ok_or("The device configuration changed.")?
                .entry(key)
                .or_insert(Value::Null);
        }
    }
    *value = replacement;
    Ok(())
}

fn set_parameter(node: &mut Value, id: &str, value: Value) -> Result<(), String> {
    let field = fields(node)
        .into_iter()
        .find(|field| field["id"] == id)
        .ok_or("Unknown device control.")?;
    let valid = match field["control"].as_str() {
        Some("number" | "integer") => {
            range(
                &value,
                field["min"].as_f64().unwrap(),
                field["max"].as_f64().unwrap(),
            ) && (!matches!(field["control"].as_str(), Some("integer"))
                && field["step"].as_f64() != Some(1.)
                || value.as_f64().unwrap().fract() == 0.0)
        }
        Some("select") => field["choices"]
            .as_array()
            .is_some_and(|choices| choices.iter().any(|choice| choice[0] == value)),
        Some("checkbox") => value.is_boolean(),
        Some("text" | "asset") => value
            .as_str()
            .is_some_and(|text| text.len() <= 2048 && !text.chars().any(char::is_control)),
        Some("numbers") => value.as_array().is_some_and(|items| {
            (1..=16).contains(&items.len()) && items.iter().all(|item| range(item, 0., 1.))
        }),
        _ => false,
    };
    if !valid {
        return Err(format!(
            "Check {}.",
            field["label"].as_str().unwrap_or("the value")
        ));
    }
    if let Some(i) = id.strip_prefix("mix-").and_then(|id| {
        children(node)
            .iter()
            .position(|child| child["nodeId"] == id)
    }) {
        let mut mix = mix_levels(node)
            .cloned()
            .unwrap_or_else(|| vec![json!(1.); children(node).len()]);
        mix[i] = value;
        if node["config"].is_null() {
            node["config"] = json!({});
        }
        node["config"]["mixLevels"] = json!(mix);
        node.as_object_mut().unwrap().remove("mixLevels");
        return Ok(());
    }
    let path = field["path"]
        .as_str()
        .ok_or("This control needs a specialized editor.")?;
    if path.starts_with("/config/envelope/") && node.pointer("/config/envelope").is_none() {
        set_pointer(
            node,
            "/config/envelope",
            json!({"attack":0.01,"decay":0.1,"sustain":0.7,"release":0.3}),
        )?;
    }
    if path.contains("/keyRange/") {
        let group = path.rsplit_once('/').unwrap().0;
        if node.pointer(group).is_none() {
            set_pointer(node, group, json!({"low":0,"high":127}))?;
        }
    }
    if path == "/config/waveform" {
        let config = node["config"]
            .as_object_mut()
            .ok_or("Missing oscillator configuration.")?;
        if value == "additive" {
            config
                .entry("partials")
                .or_insert_with(|| json!([1., 0.5, 0.25]));
        } else {
            config.remove("partials");
            config.remove("brightness");
        }
    }
    set_pointer(node, path, value)
}

fn children_mut(node: &mut Value) -> Result<&mut Vec<Value>, String> {
    node.get_mut("children")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| "Choose a device group.".into())
}

fn migrate_group_settings(group: &mut Value, mix: Option<Vec<Value>>, points: Option<Vec<Value>>) {
    if group["config"].is_null() {
        group["config"] = json!({});
    }
    if let Some(mix) = mix {
        group["config"]["mixLevels"] = json!(mix);
        group.as_object_mut().unwrap().remove("mixLevels");
    }
    if let Some(points) = points {
        group["config"]["splitPoints"] = json!(points);
        group.as_object_mut().unwrap().remove("splitPoints");
    }
}

fn new_split(points: &mut Vec<Value>, index: usize) -> Result<(), String> {
    let left = if index == 0 {
        0
    } else {
        points[index - 1].as_u64().unwrap()
    };
    let right = points
        .get(index)
        .map_or(128, |point| point.as_u64().unwrap());
    if right - left < 2 {
        return Err("Make room in this key range before adding a device.".into());
    }
    points.insert(index, json!(left + (right - left) / 2));
    Ok(())
}

fn clear_ids(node: &mut Value) {
    if let Some(object) = node.as_object_mut() {
        object.remove("nodeId");
    }
    if let Some(items) = node.get_mut("children").and_then(Value::as_array_mut) {
        for child in items {
            clear_ids(child);
        }
    }
}

fn edit(preset: &mut Value, command: Edit) -> Result<(), String> {
    let mut used = collect_ids(&preset["node"])?;
    let root = &mut preset["node"];
    let lookup = "That device no longer exists.";
    match command {
        Edit::Set {
            node,
            parameter,
            value,
        } => set_parameter(find_node_mut(root, &node).ok_or(lookup)?, &parameter, value)?,
        Edit::Move { parent, node, to } => {
            let group = find_node_mut(root, &parent).ok_or(lookup)?;
            let mut mix = mix_levels(group).cloned();
            let items = children_mut(group)?;
            let from = items
                .iter()
                .position(|item| item["nodeId"] == node)
                .ok_or(lookup)?;
            if to >= items.len() {
                return Err("Choose an available position.".into());
            }
            let moved = items.remove(from);
            items.insert(to, moved);
            if let Some(levels) = mix.as_mut() {
                let level = levels.remove(from);
                levels.insert(to, level);
            }
            migrate_group_settings(group, mix, None);
        }
        Edit::Insert {
            parent,
            index,
            mut device,
        } => {
            clear_ids(&mut device);
            assign_ids(&mut device, &mut used, 0, &mut 0)?;
            let group = find_node_mut(root, &parent).ok_or(lookup)?;
            let count = children(group).len();
            if index > count {
                return Err("Choose an available position.".into());
            }
            let mut mix = mix_levels(group).cloned();
            let mut points = split_points(group).cloned();
            if graph_mode(group) == Some("split") {
                let boundaries = points
                    .get_or_insert_with(|| (1..count).map(|i| json!(128 * i / count)).collect());
                new_split(boundaries, index.min(count - 1))?;
            }
            if let Some(levels) = mix.as_mut() {
                levels.insert(index, json!(1.));
            }
            children_mut(group)?.insert(index, device);
            migrate_group_settings(group, mix, points);
        }
        Edit::Remove {
            parent,
            node,
            remove_controls,
        } => {
            let group = find_node_mut(root, &parent).ok_or(lookup)?;
            let mut mix = mix_levels(group).cloned();
            let mut points = split_points(group).cloned();
            let items = children_mut(group)?;
            let index = items
                .iter()
                .position(|item| item["nodeId"] == node)
                .ok_or(lookup)?;
            let removed = items.remove(index);
            if let Some(levels) = mix.as_mut() {
                levels.remove(index);
            }
            if let Some(boundaries) = points.as_mut() {
                if !boundaries.is_empty() {
                    boundaries.remove(index.min(boundaries.len() - 1));
                }
            }
            migrate_group_settings(group, mix, points);
            let removed_ids = collect_ids(&removed)?;
            for key in ["quickControls", "mappings"] {
                if let Some(items) = preset["rack"].get_mut(key).and_then(Value::as_array_mut) {
                    let refers = |control: &Value| {
                        control["nodeId"]
                            .as_str()
                            .is_some_and(|id| removed_ids.contains(id))
                            || (control["nodeId"] == parent
                                && control["parameter"] == format!("mix-{node}"))
                    };
                    if items.iter().any(refers) && !remove_controls {
                        return Err("Remove the device's key controls and mappings first.".into());
                    }
                    items.retain(|item| !refers(item));
                }
            }
        }
        Edit::MapMidi {
            node,
            parameter,
            control,
        } => {
            let device = find_node_mut(root, &node).ok_or(lookup)?;
            if !automatable(device, &parameter) {
                return Err("This parameter does not support live MIDI control.".into());
            }
            if control.as_ref().is_some_and(|value| !value.valid()) {
                return Err("Invalid MIDI input assignment.".into());
            }
            let assignments = preset["rack"]
                .as_object_mut()
                .unwrap()
                .entry("mappings")
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .ok_or("Preset MIDI assignments must be a list.")?;
            let control = control.map(|value| json!(value));
            assignments.retain(|item| {
                !(item["nodeId"] == node && item["parameter"] == parameter)
                    && !control
                        .as_ref()
                        .is_some_and(|mapping| item["control"] == *mapping)
            });
            if let Some(control) = control {
                assignments.push(json!({"nodeId":node, "parameter":parameter, "control":control}));
            }
        }
        Edit::Wrap { node, mode } => {
            if !matches!(mode.as_str(), "layer" | "split" | "chain") {
                return Err("Choose a group routing.".into());
            }
            let existing = find_node_mut(root, &node).ok_or(lookup)?;
            let child = existing.take();
            *existing = json!({"type":"composite","mode":mode,"nodeId":unique_id(&mut used),"children":[child]});
        }
    }
    if preset["node"]["type"] == "composite" {
        preset["category"] = json!("composite");
    } else if matches!(preset["node"]["type"].as_str(), Some("sampler" | "kit")) {
        preset["category"] = json!("sampler");
    }
    validate(preset)
}

fn project(node: &Value) -> Value {
    json!({"id":node["nodeId"],"kind":node["type"],"mode":node["mode"],"effect":node["effectType"],
        "label":node.get("label").or_else(|| node.get("effectType")).or_else(|| node.get("mode")).unwrap_or(&node["type"]),
        "fields":fields(node),"children":children(node).iter().map(project).collect::<Vec<_>>()})
}

pub fn view(source: &str) -> Result<Value, String> {
    let preset = open(source)?;
    let mut quick = Vec::new();
    if let Some(items) = preset["rack"]["quickControls"].as_array() {
        for item in items {
            let mut matched = None;
            for_each_node(&preset["node"], &mut |node| {
                if node["nodeId"] == item["nodeId"] {
                    matched = fields(node)
                        .into_iter()
                        .find(|field| field["id"] == item["parameter"]);
                }
            });
            if let Some(field) = matched {
                quick.push(json!({ "nodeId": item["nodeId"], "field": field }));
            }
        }
    }
    Ok(json!({"view":project(&preset["node"]),"quickControls":quick,"preset":preset}))
}

pub fn apply(source: &str, command: &str) -> Result<Value, String> {
    if command.len() > MAX_JSON_BYTES {
        return Err("The graph edit is too large.".into());
    }
    let mut preset = open(source)?;
    let command = serde_json::from_str(command).map_err(|_| "Invalid rack edit.")?;
    edit(&mut preset, command)?;
    Ok(preset)
}

pub fn chain_effects(nodes: &Value) -> Result<Vec<crate::compiler::Effect>, String> {
    use crate::compiler::Effect;
    let nodes = nodes.as_array().ok_or("Expected a list of effects.")?;
    let effects = nodes
        .iter()
        .map(|node| {
            let number = |key: &str, default| {
                node["config"]
                    .get(key)
                    .or_else(|| node["params"].get(key))
                    .map_or(Ok(default), |value| {
                        value
                            .as_f64()
                            .ok_or_else(|| format!("Invalid effect parameter {key}."))
                    })
            };
            if !is_effect(node) {
                return Err("A chain can only have effects after its source.".into());
            }
            let effect = match node["effectType"].as_str() {
                Some("delay") => Effect::Delay {
                    seconds: number("seconds", 0.25)?,
                    feedback: number("feedback", 0.35)?,
                    mix: number("mix", 0.25)?,
                },
                Some("reverb") => Effect::Reverb {
                    room_size: number("room_size", 0.5)?,
                    damping: number("damping", 0.5)?,
                    mix: number("mix", 0.25)?,
                },
                _ => return Err("This effect cannot be used in a preset chain yet.".into()),
            };
            Ok(effect)
        })
        .collect::<Result<Vec<_>, String>>()?;
    if !crate::package::valid_effect_list(&effects) {
        return Err("Preset effect parameters are out of range.".into());
    }
    Ok(effects)
}

#[wasm_bindgen]
pub fn preset_chain_effects(source: &str) -> Result<String, JsValue> {
    let nodes = serde_json::from_str(source)
        .map_err(|_| JsValue::from_str("Invalid preset effect list."))?;
    let effects = chain_effects(&nodes).map_err(|err| JsValue::from_str(&err))?;
    serde_json::to_string(&effects)
        .map_err(|_| JsValue::from_str("Failed to write preset effects."))
}

#[wasm_bindgen]
pub fn preset_rack_view(source: &str) -> Result<String, JsValue> {
    view(source)
        .map(|value| value.to_string())
        .map_err(|err| JsValue::from_str(&err))
}

#[wasm_bindgen]
pub fn edit_preset_rack(source: &str, command: &str) -> Result<String, JsValue> {
    apply(source, command)
        .map(|value| value.to_string())
        .map_err(|err| JsValue::from_str(&err))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rack_graph_edits_keep_node_identity_and_reject_invalid_routes() {
        let source = r#"{"name":"Two tones","node":{"type":"composite","mode":"layer","mixLevels":[1,0.3],
            "children":[{"type":"oscillator","config":{"waveform":"triangle"}},{"type":"oscillator","config":{"waveform":"sine"}}]}}"#;
        let preset = view(source).unwrap()["preset"].clone();
        let id = preset["node"]["nodeId"].as_str().unwrap();
        let lower = preset["node"]["children"][1]["nodeId"].as_str().unwrap();
        let moved = apply(
            &preset.to_string(),
            &json!({"action":"move","parent":id,"node":lower,"to":0}).to_string(),
        )
        .unwrap();
        assert_eq!(moved["node"]["children"][0]["nodeId"], lower);
        assert_eq!(moved["node"]["config"]["mixLevels"], json!([0.3, 1]));
        let wrapped = apply(
            &moved.to_string(),
            &json!({"action":"wrap","node":id,"mode":"chain"}).to_string(),
        )
        .unwrap();
        let chain = wrapped["node"]["nodeId"].as_str().unwrap();
        let insert = json!({"action":"insert","parent":chain,"index":1,"device":{"type":"effect","effectType":"delay","config":{"seconds":0.2}}});
        let preset = apply(&wrapped.to_string(), &insert.to_string()).unwrap();
        let delay = preset["node"]["children"][1]["nodeId"].as_str().unwrap();
        let changed = apply(
            &preset.to_string(),
            &json!({"action":"set","node":delay,"parameter":"seconds","value":0.3}).to_string(),
        )
        .unwrap();
        assert_eq!(changed["node"]["children"][1]["config"]["seconds"], 0.3);
        assert!(apply(
            &preset.to_string(),
            &json!({"action":"move","parent":chain,"node":delay,"to":0}).to_string()
        )
        .is_err());
        assert!(apply(
            &preset.to_string(),
            &json!({"action":"set","node":delay,"parameter":"seconds","value":-1}).to_string()
        )
        .is_err());
    }

    #[test]
    fn a_projected_mix_control_continues_to_edit_the_same_layer_after_a_move() {
        let fixture = r#"{"node":{"type":"composite","mode":"layer","nodeId":"layer","mixLevels":[1,0.3],
            "children":[{"type":"oscillator","nodeId":"a","config":{"waveform":"triangle"}},
                        {"type":"oscillator","nodeId":"b","config":{"waveform":"sine"}}]},
            "rack":{"version":1,"quickControls":[{"nodeId":"layer","parameter":"mix-b"}]}}"#;
        let moved = apply(
            fixture,
            r#"{"action":"move","parent":"layer","node":"b","to":0}"#,
        )
        .unwrap();
        let view = view(&moved.to_string()).unwrap();
        assert_eq!(view["quickControls"][0]["field"]["value"], 0.3);
        let edited = apply(
            &moved.to_string(),
            r#"{"action":"set","node":"layer","parameter":"mix-b","value":0.6}"#,
        )
        .unwrap();
        assert_eq!(edited["node"]["config"]["mixLevels"], json!([0.6, 1]));
        assert!(apply(
            &edited.to_string(),
            r#"{"action":"remove","parent":"layer","node":"b"}"#
        )
        .is_err());
    }

    #[test]
    fn learned_cc_remains_on_its_device_after_reordering() {
        let source = r#"{"node":{"type":"composite","mode":"layer","nodeId":"mix","children":[
            {"type":"oscillator","nodeId":"synth-a","config":{"waveform":"sine","lowpass":1200}},
            {"type":"oscillator","nodeId":"synth-b","config":{"waveform":"sine"}}]}}"#;
        let learned = apply(source, r#"{"action":"mapMidi","node":"synth-a","parameter":"lowpass","control":{"kind":"cc","channel":2,"number":74}}"#).unwrap();
        let moved = apply(
            &learned.to_string(),
            r#"{"action":"move","parent":"mix","node":"synth-a","to":1}"#,
        )
        .unwrap();
        assert_eq!(moved["rack"]["mappings"][0]["nodeId"], "synth-a");
        assert!(apply(&moved.to_string(), r#"{"action":"mapMidi","node":"synth-b","parameter":"lowpass","control":{"kind":"cc","channel":2,"number":74}}"#).is_err());
        assert!(apply(&moved.to_string(), r#"{"action":"mapMidi","node":"synth-a","parameter":"mixer","control":{"kind":"cc","channel":2,"number":64}}"#).is_err());
    }

    #[test]
    fn linked_controls_require_explicit_removal() {
        let source = r#"{"name":"Split","node":{"type":"composite","nodeId":"split","mode":"split","config":{"splitPoints":[60]},
          "children":[{"type":"oscillator","nodeId":"a","config":{"waveform":"sine"}},{"type":"oscillator","nodeId":"b","config":{"waveform":"square"}}]},
          "rack":{"version":1,"quickControls":[{"nodeId":"a","parameter":"mixer"}]}}"#;
        let command = r#"{"action":"remove","parent":"split","node":"a","removeControls":true}"#;
        let edited = apply(source, command).unwrap();
        assert_eq!(edited["node"]["config"]["splitPoints"], json!([]));
        assert_eq!(edited["rack"]["quickControls"], json!([]));
        assert!(apply(source, &command.replace("true", "false")).is_err());
    }
}

//! Compact shared English pronunciation data. Kept outside the render callback.
use std::{io::Read, sync::OnceLock};

struct Lexicon {
    data: String,
    rows: Vec<u32>,
}

impl Lexicon {
    fn load() -> Self {
        let packed = include_bytes!("english/cmudict.gz");
        // The bundled gzip footer records the original byte length. Allocate once
        // and retain room for the decoder's final end-of-stream read.
        let size = u32::from_le_bytes(packed[packed.len() - 4..].try_into().unwrap()) as usize;
        let mut data = String::with_capacity(size + 64);
        flate2::read::GzDecoder::new(&packed[..])
            .read_to_string(&mut data)
            .expect("bundled English dictionary");
        let mut rows = Vec::with_capacity(data.bytes().filter(|&byte| byte == b'\n').count());
        rows.push(0);
        rows.extend(
            data.match_indices('\n')
                .filter_map(|(at, _)| (at + 1 < data.len()).then_some((at + 1) as u32)),
        );
        Self { data, rows }
    }

    fn row(&self, i: usize) -> (&str, &str) {
        let start = self.rows[i] as usize;
        let end = self
            .rows
            .get(i + 1)
            .map_or(self.data.len(), |&n| n as usize);
        self.data[start..end]
            .trim_end()
            .split_once(' ')
            .expect("dictionary entry")
    }

    fn find(&self, word: &str) -> Option<&str> {
        let i = self.rows.partition_point(|&at| {
            let entry = &self.data[at as usize..];
            entry.split_once(' ').is_some_and(|(key, _)| key < word)
        });
        let (key, sounds) = (i < self.rows.len()).then(|| self.row(i))?;
        (key == word).then_some(sounds)
    }
}

static ENGLISH: OnceLock<Lexicon> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Phone {
    pub formants: [f64; 3],
    pub seconds: f64,
    pub voiced: f64,
    pub noise: f64,
    pub vowel: bool,
    pub vowel_glide: bool,
    pub stressed: bool,
    pub burst: bool,
    pub silence: bool,
}

fn vowel(f1: f64, f2: f64, f3: f64, stress: bool) -> Phone {
    Phone {
        formants: [f1, f2, f3],
        seconds: if stress { 0.133 } else { 0.091 },
        voiced: 1.0,
        noise: 0.02,
        vowel: true,
        vowel_glide: false,
        stressed: stress,
        burst: false,
        silence: false,
    }
}

fn consonant(f1: f64, f2: f64, f3: f64, seconds: f64, voiced: f64, noise: f64) -> Phone {
    Phone {
        formants: [f1, f2, f3],
        seconds,
        voiced,
        noise,
        vowel: false,
        vowel_glide: false,
        stressed: false,
        burst: false,
        silence: false,
    }
}

fn burst(f1: f64, f2: f64, f3: f64, seconds: f64, voiced: f64, noise: f64) -> Phone {
    Phone {
        burst: true,
        ..consonant(f1, f2, f3, seconds, voiced, noise)
    }
}

fn gap(seconds: f64) -> Phone {
    Phone {
        silence: true,
        ..consonant(350.0, 1300.0, 2600.0, seconds, 0.0, 0.0)
    }
}

fn phoneme(code: &str, output: &mut Vec<Phone>) {
    let stress = code.ends_with('1') || code.ends_with('2');
    let phoneme = code.trim_end_matches(['0', '1', '2']);
    let phone = match phoneme {
        "AA" => vowel(730., 1090., 2440., stress),
        "AE" => vowel(660., 1720., 2410., stress),
        "AH" => vowel(530., 1370., 2430., stress),
        "AO" => vowel(570., 840., 2410., stress),
        "EH" => vowel(530., 1840., 2480., stress),
        "ER" => vowel(490., 1260., 1690., stress),
        "IH" => vowel(390., 1990., 2550., stress),
        "IY" => vowel(285., 2290., 3010., stress),
        "UH" => vowel(440., 1020., 2240., stress),
        "UW" => vowel(300., 870., 2240., stress),
        "AW" | "AY" | "EY" | "OW" | "OY" => {
            let (first, second) = match phoneme {
                "AW" => ([710., 1300., 2450.], [330., 900., 2250.]),
                "AY" => ([690., 1400., 2500.], [320., 2150., 2720.]),
                "EY" => ([495., 1920., 2610.], [310., 2290., 2870.]),
                "OW" => ([485., 910., 2480.], [310., 800., 2260.]),
                _ => ([550., 850., 2440.], [340., 2110., 2730.]),
            };
            output.push(vowel(first[0], first[1], first[2], stress));
            output.push(Phone {
                seconds: 0.064,
                vowel_glide: true,
                ..vowel(second[0], second[1], second[2], false)
            });
            return;
        }
        "M" => consonant(240., 930., 2360., 0.064, 0.57, 0.0),
        "N" => consonant(270., 1650., 2590., 0.064, 0.56, 0.0),
        "NG" => consonant(265., 1980., 2670., 0.077, 0.55, 0.0),
        "R" => consonant(330., 1230., 1620., 0.059, 0.72, 0.02),
        "L" => consonant(420., 1200., 2600., 0.060, 0.65, 0.02),
        "W" => consonant(285., 780., 2300., 0.061, 0.74, 0.0),
        "Y" => consonant(300., 2350., 3030., 0.057, 0.67, 0.0),
        "S" => consonant(600., 3650., 5350., 0.08, 0.0, 0.76),
        "Z" => consonant(440., 3450., 4870., 0.07, 0.24, 0.63),
        "SH" => consonant(540., 2200., 3370., 0.084, 0.0, 0.85),
        "ZH" => consonant(570., 2050., 3100., 0.076, 0.34, 0.65),
        "CH" | "JH" => {
            output.push(gap(0.022));
            burst(
                530.,
                2200.,
                3660.,
                0.090,
                if phoneme == "JH" { 0.26 } else { 0.0 },
                0.85,
            )
        }
        "F" => consonant(500., 1550., 3620., 0.078, 0.0, 0.48),
        "V" => consonant(430., 1650., 3600., 0.066, 0.37, 0.42),
        "TH" => consonant(570., 1900., 3950., 0.075, 0.0, 0.52),
        "DH" => consonant(460., 1800., 3400., 0.059, 0.44, 0.36),
        "HH" => consonant(625., 1450., 2560., 0.066, 0.0, 0.32),
        "T" | "D" => {
            output.push(gap(0.021));
            burst(
                470.,
                2070.,
                4930.,
                0.035,
                if code == "D" { 0.28 } else { 0.0 },
                0.78,
            )
        }
        "P" | "B" => {
            output.push(gap(0.017));
            burst(
                370.,
                1010.,
                3210.,
                0.036,
                if code == "B" { 0.28 } else { 0.0 },
                0.64,
            )
        }
        "K" | "G" => {
            output.push(gap(0.021));
            burst(
                510.,
                1760.,
                3040.,
                0.048,
                if code == "G" { 0.31 } else { 0.0 },
                0.69,
            )
        }
        _ => return,
    };
    output.push(phone);
}

fn say_word(word: &str, output: &mut Vec<Phone>) {
    if let Some(sounds) = ENGLISH.get_or_init(Lexicon::load).find(word) {
        for sound in sounds.split_ascii_whitespace() {
            phoneme(sound, output);
        }
        return;
    }
    // Small spelling fallback for names and words outside the lexicon.
    let mut remaining = word;
    while !remaining.is_empty() {
        if let Some((letters, sound)) = [
            ("tion", "SH AH N"),
            ("eigh", "EY"),
            ("ough", "OW"),
            ("igh", "AY"),
            ("ch", "CH"),
            ("sh", "SH"),
            ("th", "TH"),
            ("ng", "NG"),
            ("ph", "F"),
            ("ee", "IY"),
            ("oo", "UW"),
            ("oa", "OW"),
            ("ai", "EY"),
            ("ea", "IY"),
        ]
        .into_iter()
        .find(|(letters, _)| remaining.starts_with(letters))
        {
            for part in sound.split_ascii_whitespace() {
                phoneme(part, output);
            }
            remaining = &remaining[letters.len()..];
            continue;
        }
        let byte = remaining.as_bytes()[0];
        let sound = match byte {
            b'a' => "AE",
            b'b' => "B",
            b'c' | b'k' | b'q' => "K",
            b'd' => "D",
            b'e' => "EH",
            b'f' => "F",
            b'g' => "G",
            b'h' => "HH",
            b'i' => "IH",
            b'j' => "JH",
            b'l' => "L",
            b'm' => "M",
            b'n' => "N",
            b'o' => "AA",
            b'p' => "P",
            b'r' => "R",
            b's' => "S",
            b't' => "T",
            b'u' => "AH",
            b'v' => "V",
            b'w' => "W",
            b'x' => "K S",
            b'y' => "IY",
            b'z' => "Z",
            _ => "",
        };
        for part in sound.split_ascii_whitespace() {
            phoneme(part, output);
        }
        remaining = &remaining[1..];
    }
}

pub(super) fn pronounce(text: &str) -> Vec<Phone> {
    let mut output = Vec::new();
    let mut word = String::new();
    for c in text.chars().chain([' ']) {
        if c.is_ascii_alphabetic() || matches!(c, '\'' | '’') && !word.is_empty() {
            word.push(if c == '’' {
                '\''
            } else {
                c.to_ascii_lowercase()
            });
            continue;
        }
        if !word.is_empty() {
            say_word(word.trim_matches('\''), &mut output);
            word.clear();
        }
        if c.is_ascii_digit() {
            say_word(
                [
                    "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine",
                ][(c as u8 - b'0') as usize],
                &mut output,
            );
        }
        if !output.is_empty() {
            let length: f64 = match c {
                '.' | '!' | '?' => 0.19,
                ',' | ';' | ':' => 0.115,
                _ => 0.034,
            };
            if let Some(last) = output.last_mut().filter(|last| last.silence) {
                last.seconds = last.seconds.max(length);
            } else {
                output.push(gap(length));
            }
        }
    }
    while output.last().is_some_and(|phone| phone.silence) {
        output.pop();
    }
    output
}

/// Split the pronunciation of an explicitly divided word at its vowel nuclei.
pub(super) fn pronounce_syllables(parts: &[&str]) -> Option<Vec<Vec<Phone>>> {
    let spelling: String = parts
        .iter()
        .map(|part| part.trim_end_matches('-'))
        .collect();
    let phones = pronounce(&spelling);
    let nuclei: Vec<_> = phones
        .iter()
        .enumerate()
        .filter_map(|(index, phone)| {
            (phone.vowel && (index == 0 || !phones[index - 1].vowel)).then_some(index)
        })
        .collect();
    if nuclei.len() != parts.len() {
        return None;
    }
    let mut start = 0;
    let mut result = Vec::with_capacity(parts.len());
    for &nucleus in nuclei.iter().skip(1) {
        // Carry the last consonant into the next vowel.
        let end = nucleus - 1;
        result.push(phones[start..end].to_vec());
        start = end;
    }
    result.push(phones[start..].to_vec());
    Some(result)
}

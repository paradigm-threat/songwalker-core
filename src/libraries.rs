//! Pinned sample-library declarations shared by the editor and compiled scores.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::ast::{Expr, Program, Statement};

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SampleLibrary {
    pub alias: String,
    pub index: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mirrors: Vec<String>,
}

pub(crate) fn declarations(program: &Program) -> Result<Vec<SampleLibrary>, String> {
    let mut libraries = Vec::new();
    for statement in &program.statements {
        let Statement::TrackCall {
            name,
            args,
            velocity,
            play_duration,
            step,
            ..
        } = statement
        else {
            continue;
        };
        if name != "library" {
            continue;
        }
        let [
            Expr::StringLit(alias),
            Expr::StringLit(index),
            Expr::StringLit(sha256),
            mirrors @ ..,
        ] = args.as_slice()
        else {
            return Err(
                "library expects quoted alias, index URL, SHA-256, and optional mirror URLs".into(),
            );
        };
        if velocity.is_some() || play_duration.is_some() || step.is_some() {
            return Err("A sample library declaration has no duration or velocity".into());
        }
        let mirrors = mirrors
            .iter()
            .map(|mirror| match mirror {
                Expr::StringLit(url) => Ok(url.clone()),
                _ => Err("A sample library mirror must be a quoted URL"),
            })
            .collect::<Result<Vec<_>, _>>()?;
        libraries.push(SampleLibrary {
            alias: alias.clone(),
            index: index.clone(),
            sha256: sha256.to_ascii_lowercase(),
            mirrors,
        });
    }
    validate(&libraries)?;
    Ok(libraries)
}

pub(crate) fn validate(libraries: &[SampleLibrary]) -> Result<(), String> {
    if libraries.len() > 8 {
        return Err("A song can declare up to eight sample libraries".into());
    }
    let mut aliases = HashSet::new();
    for library in libraries {
        if library.alias.is_empty()
            || library.alias.len() > 64
            || !library
                .alias
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(format!("Invalid sample library alias '{}'", library.alias));
        }
        if !aliases.insert(&library.alias) {
            return Err(format!(
                "Duplicate sample library alias '{}'",
                library.alias
            ));
        }
        if library.sha256.len() != 64 || !library.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "Sample library '{}' needs a SHA-256 digest",
                library.alias
            ));
        }
        if library.mirrors.len() > 3 {
            return Err("A sample library can declare up to three mirrors".into());
        }
        for url in std::iter::once(&library.index).chain(&library.mirrors) {
            let supported = url.starts_with("https://")
                || url.starts_with("./")
                || (url.starts_with('/') && !url.starts_with("//"));
            if !supported
                || url.len() > 2048
                || url.contains(['\\', '#'])
                || url.chars().any(char::is_whitespace)
            {
                return Err(format!(
                    "Invalid index URL for sample library '{}'",
                    library.alias
                ));
            }
        }
    }
    Ok(())
}

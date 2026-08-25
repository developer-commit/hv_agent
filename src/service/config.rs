use std::fs;
use std::path::PathBuf;

use crate::error::{AppError, AppResult};
use crate::model::ResolvedVm;

const CONFIG_DIRECTORY: &str = "HvAgent";
const CONFIG_FILE: &str = "config.toml";

pub fn load_default_vm() -> AppResult<ResolvedVm> {
    let path = config_path()?;
    let contents = fs::read_to_string(&path)
        .map_err(|error| AppError::io("read default VM configuration", error))?;
    decode(&contents).map_err(|message| {
        AppError::operation(
            "read default VM configuration",
            format!("{}: {message}", path.display()),
        )
    })
}

pub fn save_default_vm(vm: &ResolvedVm) -> AppResult<PathBuf> {
    let path = config_path()?;
    let directory = path.parent().ok_or_else(|| {
        AppError::operation("save default VM", "configuration path has no parent")
    })?;
    fs::create_dir_all(directory)
        .map_err(|error| AppError::io("create default VM configuration directory", error))?;
    fs::write(&path, encode(vm))
        .map_err(|error| AppError::io("write default VM configuration", error))?;
    Ok(path)
}

fn config_path() -> AppResult<PathBuf> {
    let local_app_data = std::env::var_os("LOCALAPPDATA").ok_or_else(|| {
        AppError::operation("locate default VM configuration", "LOCALAPPDATA is not set")
    })?;
    Ok(PathBuf::from(local_app_data)
        .join(CONFIG_DIRECTORY)
        .join(CONFIG_FILE))
}

fn encode(vm: &ResolvedVm) -> String {
    format!(
        "version = 1\nvm_name = \"{}\"\nvm_id = \"{}\"\n",
        escape(&vm.name),
        escape(&vm.id)
    )
}

fn decode(contents: &str) -> Result<ResolvedVm, String> {
    let mut version = None;
    let mut name = None;
    let mut id = None;

    for (index, raw_line) in contents.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| format!("line {} is not a key/value pair", index + 1))?;
        match key.trim() {
            "version" => {
                version = Some(
                    value
                        .trim()
                        .parse::<u32>()
                        .map_err(|_| format!("line {} has an invalid version", index + 1))?,
                );
            }
            "vm_name" => name = Some(unescape(value.trim(), index + 1)?),
            "vm_id" => id = Some(unescape(value.trim(), index + 1)?),
            key => return Err(format!("line {} has unknown key `{key}`", index + 1)),
        }
    }

    if version != Some(1) {
        return Err("unsupported or missing configuration version".to_owned());
    }
    ResolvedVm::new(
        name.ok_or_else(|| "vm_name is missing".to_owned())?,
        id.ok_or_else(|| "vm_id is missing".to_owned())?,
    )
    .map_err(str::to_owned)
}

fn escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            other => escaped.push(other),
        }
    }
    escaped
}

fn unescape(value: &str, line: usize) -> Result<String, String> {
    let inner = value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .ok_or_else(|| format!("line {line} must contain a quoted string"))?;
    let mut characters = inner.chars();
    let mut unescaped = String::with_capacity(inner.len());
    while let Some(character) = characters.next() {
        if character != '\\' {
            unescaped.push(character);
            continue;
        }
        let escaped = characters
            .next()
            .ok_or_else(|| format!("line {line} ends with an incomplete escape"))?;
        unescaped.push(match escaped {
            '\\' => '\\',
            '"' => '"',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            _ => return Err(format!("line {line} contains an unsupported escape")),
        });
    }
    Ok(unescaped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_vm_configuration_round_trips() {
        let expected =
            ResolvedVm::new("VM \\\"한글\"", "f2e73c1b-4a5d-4af7-a856-c9eb8c7443aa").unwrap();
        let decoded = decode(&encode(&expected)).unwrap();
        assert_eq!(decoded, expected);
    }

    #[test]
    fn default_vm_configuration_rejects_unknown_version() {
        let contents = "version = 2\nvm_name = \"VM\"\nvm_id = \"id\"\n";
        assert!(decode(contents).is_err());
    }
}

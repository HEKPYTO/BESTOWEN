use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug)]
pub(crate) struct Site {
    pub(crate) file: String,
    pub(crate) line: u64,
    pub(crate) character: u64,
}

#[derive(Default)]
pub(crate) struct Flags {
    values: HashMap<String, Vec<String>>,
}

impl Flags {
    pub(crate) fn get_all(&self, key: &str) -> Vec<String> {
        self.values.get(key).cloned().unwrap_or_default()
    }

    pub(crate) fn get_one(&self, key: &str) -> Option<String> {
        self.values.get(key).and_then(|list| list.last().cloned())
    }

    pub(crate) fn get_bool(&self, key: &str) -> bool {
        matches!(self.get_one(key).as_deref(), Some("true") | Some("1"))
    }
}

pub(crate) fn parse_flags(
    args: &[String],
    value_flags: &[&str],
    bool_flags: &[&str],
) -> Result<Flags, String> {
    let mut flags = Flags::default();
    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        if let Some(stripped) = arg.strip_prefix("--") {
            let (name, inline) = match stripped.split_once('=') {
                Some((name, value)) => (name.to_string(), Some(value.to_string())),
                None => (stripped.to_string(), None),
            };
            let is_bool = bool_flags.contains(&name.as_str());
            if !value_flags.contains(&name.as_str()) && !is_bool {
                return Err(format!("unknown option --{name}"));
            }
            let value = match inline {
                Some(value) if is_bool => match value.as_str() {
                    "true" | "1" => "true".to_string(),
                    "false" | "0" => "false".to_string(),
                    _ => return Err(format!("invalid value for --{name}: '{value}'")),
                },
                Some(value) => value,
                None if is_bool => "true".to_string(),
                None => {
                    i += 1;
                    if i >= args.len() {
                        return Err(format!("--{name} needs a value"));
                    }
                    args[i].clone()
                }
            };
            flags.values.entry(name).or_default().push(value);
        } else {
            return Err(format!("unexpected argument {arg}"));
        }
        i += 1;
    }
    Ok(flags)
}

pub(crate) fn absolutize(path: &Path) -> PathBuf {
    if let Ok(canonical) = path.canonicalize() {
        return canonical;
    }
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut out = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::RootDir => out.push("/"),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
        }
    }
    out
}

pub(crate) fn walk_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.is_file() {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

pub(crate) fn name_valid(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
}

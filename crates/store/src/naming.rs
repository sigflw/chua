use anyhow::{Result, ensure};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

// Percent escapes are reversible and preserve distinctions between unsafe source
// characters, rather than silently flattening different IDs to the same name.
fn component(value: &str) -> Result<String> {
    ensure!(
        !value.is_empty() && value != "." && value != "..",
        "empty or traversal component in dataset ID"
    );
    let mut name = String::new();
    for (i, byte) in value.bytes().enumerate() {
        if byte.is_ascii_alphanumeric()
            || b"-_,+".contains(&byte)
            || (byte == b'.' && i + 1 < value.len())
        {
            name.push(char::from(byte));
        } else {
            name.push_str(&format!("%{byte:02X}"));
        }
    }
    let stem = name.split('.').next().unwrap().to_ascii_uppercase();
    if ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'))
    {
        name = format!("%{:02X}{}", name.as_bytes()[0], &name[1..]);
    }
    ensure!(
        name.len() <= 240,
        "dataset ID component is too long for an artifact directory"
    );
    Ok(name)
}
fn occupied(parent: &Path) -> Result<HashSet<String>> {
    if !parent.exists() {
        return Ok(HashSet::new());
    }
    Ok(fs::read_dir(parent)?
        .map(|entry| entry.map(|e| e.file_name().to_string_lossy().to_lowercase()))
        .collect::<std::io::Result<_>>()?)
}

pub(super) fn directory(root: &Path, id: &str, reserved: &[String]) -> Result<String> {
    let components = id.split('/').map(component).collect::<Result<Vec<_>>>()?;
    let mut parent = PathBuf::from("data");
    // Reuse the actual spelling of existing parent directories on all platforms.
    for part in &components[..components.len() - 1] {
        let full = root.join(&parent);
        ensure!(
            !full.symlink_metadata().is_ok_and(|m| m.is_symlink()),
            "symlink in artifact directory"
        );
        for n in 1..u64::MAX {
            let candidate = if n == 1 {
                part.clone()
            } else {
                format!("{part}-{n}")
            };
            let existing = if full.exists() {
                fs::read_dir(&full)?
                    .collect::<std::io::Result<Vec<_>>>()?
                    .into_iter()
                    .find(|e| {
                        e.file_name()
                            .to_string_lossy()
                            .eq_ignore_ascii_case(&candidate)
                    })
            } else {
                None
            };
            match existing {
                Some(entry) => {
                    let kind = entry.file_type()?;
                    ensure!(!kind.is_symlink(), "symlink in artifact directory");
                    if kind.is_dir() {
                        parent.push(entry.file_name());
                        break;
                    }
                }
                None => {
                    parent.push(candidate);
                    break;
                }
            }
        }
    }
    let taken = occupied(&root.join(&parent))?;
    for n in 1..u64::MAX {
        let base = components.last().unwrap();
        let name = if n == 1 {
            base.clone()
        } else {
            format!("{base}-{n}")
        };
        let relative = parent.join(&name).to_string_lossy().replace('\\', "/");
        if !taken.contains(&name.to_lowercase())
            && !reserved.iter().any(|d| d.eq_ignore_ascii_case(&relative))
        {
            return Ok(relative);
        }
    }
    anyhow::bail!("artifact directory names exhausted")
}

pub(super) fn artifact(root: &Path, directory: &str, first: &str, last: &str) -> Result<String> {
    let label = |s: &str| component(&s.replace(':', "").replace(' ', "T"));
    let base = format!("{}--{}", label(first)?, label(last)?);
    let taken = occupied(&root.join(directory))?;
    for n in 1..u64::MAX {
        let name = if n == 1 {
            format!("{base}.nc")
        } else {
            format!("{base}-{n}.nc")
        };
        if !taken.contains(&name.to_lowercase()) {
            return Ok(format!("{directory}/{name}"));
        }
    }
    anyhow::bail!("artifact filenames exhausted")
}

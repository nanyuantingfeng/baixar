//! Cross-platform filename sanitization and collision-safe filename picking.
//! Cross-platform filename sanitization and collision-safe naming.

use std::path::{Path, PathBuf};

/// Incomplete download suffix matching Baixar's lifecycle contract.
pub const INCOMPLETE_SUFFIX: &str = ".baixar";
pub const PART_STATE_SUFFIX: &str = ".baixar.partstate.json";

const MAX_COMPONENT_BYTES: usize = 254;
const MAX_EXTENSION_BYTES: usize = 24;
const FALLBACK_NAME: &str = "download";
const REPLACEMENT: char = '_';

pub fn sanitize_filename(component: &str) -> String {
    let replaced: String = component
        .chars()
        .map(|ch| if is_forbidden_character(ch) { REPLACEMENT } else { ch })
        .collect();
    let trimmed = replaced.trim_end_matches(['.', ' ']);
    let dereserved = dereserve_name(trimmed);
    let clamped = clamp_component(&dereserved);
    if clamped.is_empty() {
        FALLBACK_NAME.to_string()
    } else {
        clamped
    }
}

/// Choose a non-colliding filename in `save_dir`, checking final path and `.baixar` staging path.
pub fn pick_unique_filename(save_dir: &Path, desired: &str) -> String {
    let clean = sanitize_filename(desired);
    if !candidate_exists(save_dir, &clean) {
        return clean;
    }

    let (stem, ext) = split_stem_ext(&clean);
    for n in 1..=9999u32 {
        let suffix = format!(" ({n})");
        let candidate = match ext {
            Some(ext) => {
                let budget = MAX_COMPONENT_BYTES.saturating_sub(suffix.len() + ext.len() + 1);
                let trimmed_stem = truncate_utf8(stem, budget).trim_end_matches(['.', ' ']);
                format!("{trimmed_stem}{suffix}.{ext}")
            }
            None => {
                let budget = MAX_COMPONENT_BYTES.saturating_sub(suffix.len());
                let trimmed_stem = truncate_utf8(stem, budget).trim_end_matches(['.', ' ']);
                format!("{trimmed_stem}{suffix}")
            }
        };
        if !candidate_exists(save_dir, &candidate) {
            return candidate;
        }
    }

    let fallback_tag = uuid::Uuid::new_v4().simple().to_string();
    format!("{}_{}", truncate_utf8(stem, 200), &fallback_tag[..8])
}

pub fn incomplete_path(final_path: &Path) -> PathBuf {
    let mut os = final_path.as_os_str().to_os_string();
    os.push(INCOMPLETE_SUFFIX);
    PathBuf::from(os)
}

pub fn part_state_path(final_path: &Path) -> PathBuf {
    let mut os = final_path.as_os_str().to_os_string();
    os.push(PART_STATE_SUFFIX);
    PathBuf::from(os)
}

fn candidate_exists(save_dir: &Path, name: &str) -> bool {
    let final_path = save_dir.join(name);
    let staging_path = incomplete_path(&final_path);
    final_path.exists() || staging_path.exists()
}

fn split_stem_ext(name: &str) -> (&str, Option<&str>) {
    if let Some(dot) = name.rfind('.')
        && dot > 0
        && name.len() - dot - 1 <= MAX_EXTENSION_BYTES
    {
        return (&name[..dot], Some(&name[dot + 1..]));
    }
    (name, None)
}

fn is_forbidden_character(character: char) -> bool {
    matches!(
        character,
        '\0'..='\u{1f}' | '\u{7f}' | '<' | '>' | '"' | '|' | '?' | '*' | '/' | '\\' | ':'
    )
}

fn dereserve_name(name: &str) -> String {
    let stem_end = name.find('.').unwrap_or(name.len());
    let (stem, rest) = name.split_at(stem_end);
    if is_reserved_stem(stem) {
        format!("{stem}_{rest}")
    } else {
        name.to_string()
    }
}

fn is_reserved_stem(stem: &str) -> bool {
    let upper = stem.to_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let Some(suffix) = upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
    else {
        return false;
    };
    matches!(
        suffix,
        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
    )
}

fn clamp_component(name: &str) -> String {
    if name.len() <= MAX_COMPONENT_BYTES {
        return name.to_string();
    }
    if let Some(dot) = name.rfind('.')
        && dot > 0
    {
        let extension_bytes = name.len() - dot - 1;
        if extension_bytes > 0 && extension_bytes <= MAX_EXTENSION_BYTES {
            let stem_budget = MAX_COMPONENT_BYTES - extension_bytes - 1;
            let stem = truncate_utf8(&name[..dot], stem_budget).trim_end_matches(['.', ' ']);
            let extension = &name[dot + 1..];
            return format!("{stem}.{extension}");
        }
    }
    truncate_utf8(name, MAX_COMPONENT_BYTES)
        .trim_end_matches(['.', ' '])
        .to_string()
}

fn truncate_utf8(value: &str, max_bytes: usize) -> &str {
    if value.len() <= max_bytes {
        return value;
    }
    let mut end = max_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_reserved_and_forbidden_names() {
        assert_eq!(sanitize_filename("normal.zip"), "normal.zip");
        assert_eq!(sanitize_filename("资料.tar.gz"), "资料.tar.gz");
        assert_eq!(sanitize_filename("a:b/c\\d.txt"), "a_b_c_d.txt");
        assert_eq!(sanitize_filename("con.txt"), "con_.txt");
        assert_eq!(sanitize_filename("trailing. "), "trailing");
        assert_eq!(sanitize_filename(".."), "download");
        assert_eq!(sanitize_filename(""), "download");
    }

    #[test]
    fn picks_unique_filename_when_existing_or_staging_exists() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(pick_unique_filename(dir.path(), "demo.zip"), "demo.zip");
        std::fs::write(dir.path().join("demo.zip"), b"a").unwrap();
        assert_eq!(pick_unique_filename(dir.path(), "demo.zip"), "demo (1).zip");
        std::fs::write(dir.path().join("demo (1).zip.baixar"), b"b").unwrap();
        assert_eq!(pick_unique_filename(dir.path(), "demo.zip"), "demo (2).zip");
    }
}

use std::path::{Component, Path, PathBuf};

use crate::RuntimeError;
use crate::filesystem::read_dir_sorted;

pub(crate) fn count_yaml_files(directory: &Path) -> Result<u64, RuntimeError> {
    let mut count = 0;
    for entry in read_dir_sorted(directory)? {
        if entry.is_file && is_yaml_path(&entry.path) {
            count += 1;
        }
    }
    Ok(count)
}

pub(crate) fn is_yaml_path(path: &Path) -> bool {
    path.extension()
        .map(|extension| {
            let extension = extension.to_string_lossy();
            extension.eq_ignore_ascii_case("yaml") || extension.eq_ignore_ascii_case("yml")
        })
        .unwrap_or(false)
}

pub(crate) fn project_path(root: &Path, path: &Path) -> String {
    // One named through a link (macOS's /var is /private/var) is still under
    // the root it resolves into.
    let resolved = || {
        let root = std::fs::canonicalize(root).ok()?;
        std::fs::canonicalize(path)
            .ok()?
            .strip_prefix(&root)
            .ok()
            .map(Path::to_path_buf)
    };
    let within = path
        .strip_prefix(root)
        .ok()
        .map(Path::to_path_buf)
        .or_else(resolved);
    within
        .as_deref()
        .unwrap_or(path)
        .components()
        .filter_map(|component| match component {
            Component::Normal(segment) => Some(segment.to_string_lossy().into_owned()),
            Component::CurDir => Some(".".to_owned()),
            Component::ParentDir => Some("..".to_owned()),
            Component::Prefix(_) | Component::RootDir => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

pub(crate) fn display_path(path: &Path) -> String {
    // Rendered by component so a Windows drive prefix contributes exactly one
    // separator: `C:\x` must render as `C:/x`, never `C://x`.
    let mut rendered = String::new();
    let mut needs_separator = false;
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => {
                rendered.push_str(&prefix.as_os_str().to_string_lossy());
                needs_separator = false;
            }
            Component::RootDir => {
                rendered.push('/');
                needs_separator = false;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if needs_separator {
                    rendered.push('/');
                }
                rendered.push_str("..");
                needs_separator = true;
            }
            Component::Normal(segment) => {
                if needs_separator {
                    rendered.push('/');
                }
                rendered.push_str(&segment.to_string_lossy());
                needs_separator = true;
            }
        }
    }
    rendered
}

pub(crate) fn lexical_normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if normalized.as_os_str().is_empty()
                    || normalized
                        .components()
                        .next_back()
                        .is_some_and(|component| component == Component::ParentDir)
                {
                    normalized.push("..");
                } else {
                    normalized.pop();
                }
            }
            Component::Normal(segment) => normalized.push(segment),
        }
    }
    if normalized.as_os_str().is_empty() {
        normalized.push(".");
    }
    normalized
}

pub(crate) fn is_safe_url_path_identifier(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty()
        && value.len() <= 200
        && !value
            .chars()
            .any(|character| character.is_control() || matches!(character, '/' | '?' | '#'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexical_normalize_preserves_current_directory() {
        assert_eq!(lexical_normalize(Path::new(".")), PathBuf::from("."));
        assert_eq!(lexical_normalize(Path::new("skill/..")), PathBuf::from("."));
    }

    #[test]
    fn display_path_renders_posix_shapes() {
        assert_eq!(display_path(Path::new("/a/b")), "/a/b");
        assert_eq!(display_path(Path::new("a/b")), "a/b");
        assert_eq!(display_path(Path::new("../a")), "../a");
        assert_eq!(display_path(Path::new("/")), "/");
    }

    #[cfg(windows)]
    #[test]
    fn windows_display_path_keeps_single_separator_after_drive() {
        assert_eq!(
            display_path(Path::new("C:\\runx-repro\\demo")),
            "C:/runx-repro/demo"
        );
        assert_eq!(display_path(Path::new("C:\\")), "C:/");
    }

    #[test]
    fn lexical_normalize_keeps_leading_parent_segments() {
        assert_eq!(
            lexical_normalize(Path::new("../skill")),
            PathBuf::from("../skill")
        );
        assert_eq!(
            lexical_normalize(Path::new("../../skill")),
            PathBuf::from("../../skill")
        );
    }
}

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkspaceState {
    pub roots: Vec<String>,
    pub active_cwd: Option<String>,
    pub scratch_root: Option<String>,
}

impl WorkspaceState {
    pub fn with_initial_root(root: Option<&str>) -> Result<Self, String> {
        let mut state = Self::default();
        if let Some(root) = root {
            state.add_and_activate(root)?;
        }
        Ok(state)
    }

    pub fn add_and_activate(&mut self, path: impl AsRef<Path>) -> Result<String, String> {
        let canonical = canonical_directory(path.as_ref())?;
        let canonical_string = canonical.to_string_lossy().into_owned();
        if !self.roots.contains(&canonical_string) {
            self.roots.push(canonical_string.clone());
        }
        self.active_cwd = Some(canonical_string.clone());
        Ok(canonical_string)
    }

    pub fn activate(&mut self, path: impl AsRef<Path>) -> Result<String, String> {
        let canonical = canonical_directory(path.as_ref())?
            .to_string_lossy()
            .into_owned();
        if !self.roots.contains(&canonical) {
            return Err(format!("workspace root is not registered: {canonical}"));
        }
        self.active_cwd = Some(canonical.clone());
        Ok(canonical)
    }

    pub fn remove(&mut self, path: impl AsRef<Path>) -> Result<(), String> {
        let canonical = canonical_directory(path.as_ref())?
            .to_string_lossy()
            .into_owned();
        self.roots.retain(|root| root != &canonical);
        if self.active_cwd.as_deref() == Some(canonical.as_str()) {
            self.active_cwd = self.roots.last().cloned();
        }
        if self.scratch_root.as_deref() == Some(canonical.as_str()) {
            self.scratch_root = None;
        }
        Ok(())
    }

    pub fn contains(&self, path: impl AsRef<Path>) -> bool {
        path.as_ref()
            .canonicalize()
            .ok()
            .map(|canonical| {
                let canonical = canonical.to_string_lossy();
                self.roots.iter().any(|root| root == canonical.as_ref())
            })
            .unwrap_or(false)
    }

    pub fn create_scratch(
        &mut self,
        scratch_base: &Path,
        task_description: &str,
    ) -> Result<String, String> {
        std::fs::create_dir_all(scratch_base).map_err(|error| {
            format!(
                "failed to create scratch base {}: {error}",
                scratch_base.display()
            )
        })?;
        let slug = task_slug(task_description);
        let mut suffix = 1usize;
        loop {
            let name = if suffix == 1 {
                slug.clone()
            } else {
                format!("{slug}-{suffix}")
            };
            let candidate = scratch_base.join(name);
            match std::fs::create_dir(&candidate) {
                Ok(()) => {
                    let canonical = candidate
                        .canonicalize()
                        .map_err(|error| format!("failed to canonicalize scratch: {error}"))?
                        .to_string_lossy()
                        .into_owned();
                    self.roots.push(canonical.clone());
                    self.active_cwd = Some(canonical.clone());
                    self.scratch_root = Some(canonical.clone());
                    return Ok(canonical);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    suffix += 1;
                }
                Err(error) => {
                    return Err(format!(
                        "failed to create scratch directory {}: {error}",
                        candidate.display()
                    ));
                }
            }
        }
    }
}

pub fn extract_explicit_directories(message: &str) -> Vec<PathBuf> {
    let mut directories = Vec::new();
    for token in message.split_whitespace() {
        let candidate = token.trim_matches(|character: char| {
            matches!(
                character,
                '"' | '\'' | '`' | ',' | ';' | ':' | '(' | ')' | '[' | ']'
            )
        });
        if !candidate.starts_with('/') {
            continue;
        }
        if candidate == "/tmp" && message.trim_start().starts_with("/tmp") {
            continue;
        }
        let path = PathBuf::from(candidate);
        if path.is_dir() {
            if let Ok(canonical) = path.canonicalize() {
                if !directories.contains(&canonical) {
                    directories.push(canonical);
                }
            }
        }
    }
    directories
}

pub fn remove_explicit_directories(message: &str, directories: &[PathBuf]) -> String {
    let tokens = message.split_whitespace().collect::<Vec<_>>();
    let is_directory = |token: &str| {
        let candidate = token.trim_matches(|character: char| {
            matches!(
                character,
                '"' | '\'' | '`' | ',' | ';' | ':' | '(' | ')' | '[' | ']'
            )
        });
        let canonical = Path::new(candidate).canonicalize().ok();
        directories
            .iter()
            .any(|directory| canonical.as_ref().is_some_and(|candidate| candidate == directory))
    };

    tokens
        .iter()
        .enumerate()
        .filter_map(|(index, token)| {
            if is_directory(token) {
                return None;
            }
            let introduces_path = matches!(
                token.to_ascii_lowercase().as_str(),
                "at" | "from" | "in" | "inside" | "to" | "under"
            ) && tokens.get(index + 1).is_some_and(|next| is_directory(next));
            (!introduces_path).then_some(*token)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn canonical_directory(path: &Path) -> Result<PathBuf, String> {
    if !path.is_dir() {
        return Err(format!("directory not found: {}", path.display()));
    }
    path.canonicalize()
        .map_err(|error| format!("failed to canonicalize {}: {error}", path.display()))
}

fn task_slug(description: &str) -> String {
    let mut slug = String::new();
    let mut last_was_dash = false;
    for character in description.to_lowercase().chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character);
            last_was_dash = false;
        } else if !last_was_dash && !slug.is_empty() {
            slug.push('-');
            last_was_dash = true;
        }
        if slug.len() >= 48 {
            break;
        }
    }
    let slug = slug.trim_matches('-');
    if slug.is_empty() {
        "workspace".to_string()
    } else {
        slug.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn explicit_directories_are_extracted_and_removed() {
        let directory = tempdir().expect("tempdir");
        let message = format!("go to {} and git checkout main", directory.path().display());
        let directories = extract_explicit_directories(&message);
        assert_eq!(directories.len(), 1);
        assert_eq!(
            remove_explicit_directories(&message, &directories),
            "go and git checkout main"
        );
    }

    #[test]
    fn scratch_creation_uses_collision_suffixes() {
        let directory = tempdir().expect("tempdir");
        let mut state = WorkspaceState::default();
        let first = state
            .create_scratch(directory.path(), "Build TikTok clone")
            .expect("first scratch");
        let second = state
            .create_scratch(directory.path(), "Build TikTok clone")
            .expect("second scratch");
        assert!(first.ends_with("build-tiktok-clone"));
        assert!(second.ends_with("build-tiktok-clone-2"));
    }

    #[test]
    fn tmp_slash_command_is_not_treated_as_a_workspace_directory() {
        let directory = tempdir().expect("tempdir");
        let message = format!(
            "/tmp resolve git status in {}",
            directory.path().display()
        );
        let directories = extract_explicit_directories(&message);
        assert_eq!(directories, vec![directory.path().canonicalize().unwrap()]);
        assert_eq!(
            remove_explicit_directories(&message, &directories),
            "/tmp resolve git status"
        );
    }
}

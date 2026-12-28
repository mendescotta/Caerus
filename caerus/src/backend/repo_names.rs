// SPDX-License-Identifier: GPL-3.0-or-later
use std::collections::HashMap;
use std::path::PathBuf;

fn state_file_path() -> Option<PathBuf> {
    crate::backend::user_dirs::config_file("repo-names.conf")
}

pub struct RepoNames {
    map: HashMap<String, String>,
}

impl RepoNames {
    pub fn load() -> Self {
        let mut map = HashMap::new();
        if let Some(path) = state_file_path() {
            if let Ok(contents) = std::fs::read_to_string(&path) {
                for line in contents.lines() {
                    if let Some((url, name)) = line.split_once('\t') {
                        if !url.is_empty() && !name.is_empty() {
                            map.insert(url.to_string(), name.to_string());
                        }
                    }
                }
            }
        }
        Self { map }
    }

    fn save(&self) {
        let mut contents = String::new();
        for (url, name) in &self.map {
            contents.push_str(url);
            contents.push('\t');
            contents.push_str(name);
            contents.push('\n');
        }
        crate::backend::user_dirs::save_setting(state_file_path(), &contents);
    }

    pub fn get(&self, url: &str) -> Option<&str> {
        self.map.get(url).map(String::as_str)
    }

    pub fn set(&mut self, url: &str, name: &str) {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            self.map.remove(url);
        } else {
            self.map.insert(url.to_string(), trimmed.to_string());
        }
        self.save();
    }
}

pub fn display_repo(url: &str) -> &str {
    url.strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_repo_strips_web_schemes_only() {
        assert_eq!(
            display_repo("https://repo-default.voidlinux.org/current"),
            "repo-default.voidlinux.org/current"
        );
        assert_eq!(
            display_repo("http://mirror.example/void"),
            "mirror.example/void"
        );
        assert_eq!(
            display_repo("ftp://mirror.example/void"),
            "ftp://mirror.example/void"
        );
        assert_eq!(
            display_repo("/var/cache/local-repo"),
            "/var/cache/local-repo"
        );
        assert_eq!(display_repo("repo.example/current"), "repo.example/current");
    }
}

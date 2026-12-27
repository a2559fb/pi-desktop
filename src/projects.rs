//! Project grouping and workspace-folder metadata.
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;

#[derive(Clone, Default, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct Project {
    pub parent: Option<String>,
    pub collapsed: Option<bool>,
    pub pinned: bool,
    pub archived: bool,
    pub hidden: bool,
    #[serde(skip)]
    pub alias_of: Option<String>,
}

#[derive(Default)]
pub struct Projects(pub BTreeMap<String, Project>);

impl Serialize for Projects {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let visible: BTreeMap<&String, &Project> = self
            .0
            .iter()
            .filter(|(_, p)| p.alias_of.is_none())
            .collect();
        visible.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Projects {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let map = BTreeMap::<String, Project>::deserialize(deserializer)?;
        Ok(Projects(
            map.into_iter()
                .filter(|(_, p)| p.alias_of.is_none())
                .collect(),
        ))
    }
}

impl Projects {
    pub fn from_config(config: &serde_json::Value) -> Self {
        let mut projects = Self::default();
        if let Some(records) = config["projects"].as_object() {
            for (cwd, record) in records {
                if !cwd.is_empty()
                    && let Ok(p) = serde_json::from_value(record.clone())
                {
                    projects.0.insert(cwd.clone(), p);
                }
            }
        }
        // Import legacy pins only when no explicit per-folder choice exists.
        if let Some(pins) = config["pinnedProjects"].as_array() {
            for path in pins
                .iter()
                .filter_map(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                projects.0.entry(path.into()).or_insert_with(|| Project {
                    pinned: true,
                    ..Default::default()
                });
            }
        }
        projects
    }

    pub fn root<'a>(&'a self, path: &'a str) -> &'a str {
        let Some(entry) = self.0.get(path) else {
            return path;
        };
        if let Some(alias) = entry.alias_of.as_deref() {
            return self.root(alias);
        }
        entry
            .parent
            .as_deref()
            .filter(|root| self.0.get(*root).is_some_and(|p| p.parent.is_none()))
            .unwrap_or(path)
    }

    pub fn is_alias(&self, path: &str) -> bool {
        self.0.get(path).is_some_and(|p| p.alias_of.is_some())
    }

    pub fn register_workspace(&mut self, workspace: &str, root: &str) {
        if workspace.is_empty() || root.is_empty() || workspace == root {
            return;
        }
        let root = self.root(root).to_string();
        self.0.insert(
            workspace.to_string(),
            Project {
                parent: Some(root.clone()),
                alias_of: Some(root),
                ..Default::default()
            },
        );
    }

    pub fn clear_aliases(&mut self) {
        self.0.retain(|_, p| p.alias_of.is_none());
    }

    pub fn roots(&self) -> Vec<String> {
        self.0
            .iter()
            .filter(|(_, p)| p.alias_of.is_none() && p.parent.is_none())
            .map(|(path, _)| path.clone())
            .collect()
    }

    pub fn folders(&self, root: &str) -> Vec<String> {
        let root = self.root(root).to_string();
        let mut folders = vec![root.clone()];
        folders.extend(self.members(&root).into_iter().filter(|path| path != &root));
        folders
    }

    pub fn archived(&self, path: &str) -> bool {
        self.0.get(self.root(path)).is_some_and(|p| p.archived)
    }

    pub fn hidden(&self, path: &str) -> bool {
        self.0.get(self.root(path)).is_some_and(|p| p.hidden)
    }

    pub fn members(&self, root: &str) -> Vec<String> {
        let root = self.root(root);
        self.0
            .iter()
            .filter(|(path, p)| {
                p.alias_of.is_none() && p.parent.as_deref() == Some(root) && path.as_str() != root
            })
            .map(|(path, _)| path.clone())
            .collect()
    }

    pub fn delete_project(&mut self, path: &str) {
        let root = self.root(path).to_string();
        let entry = self.0.entry(root).or_default();
        entry.hidden = true;
        entry.archived = false;
    }

    // Do not silently move another project's children or create nested groups.
    pub fn attach(&mut self, root: &str, path: &str) -> bool {
        if path.is_empty()
            || root.is_empty()
            || path == root
            || self.is_alias(path)
            || self.is_alias(root)
            || self.root(root) != root
            || self.root(path) != path
            || self.0.values().any(|p| p.parent.as_deref() == Some(path))
        {
            return false;
        }
        self.0.entry(root.into()).or_default().collapsed = Some(false);
        self.0.entry(path.into()).or_default().parent = Some(root.into());
        true
    }

    pub fn expanded(&self, root: &str, last_activity: i64, now: i64) -> bool {
        let project = self.0.get(root);
        let old = last_activity > 0 && last_activity < now - 14 * 86_400_000;
        !project.and_then(|p| p.collapsed).unwrap_or_else(|| {
            project.is_some_and(|p| p.archived) || (old && !project.is_some_and(|p| p.pinned))
        })
    }
}

pub fn valid_sort(sort: &str) -> bool {
    matches!(sort, "recent" | "prompt" | "response" | "name" | "sessions")
}

pub fn sort_time(sort: &str, modified: i64, prompt: i64, response: i64) -> i64 {
    match sort {
        "prompt" => prompt,
        "response" => response,
        _ => modified.max(prompt).max(response),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn groups_are_flat_and_reversible() {
        let mut groups = Projects::default();
        assert!(groups.attach("a", "b"));
        assert!(groups.attach("a", "c"));
        assert!(!groups.attach("d", "a"));
        assert!(!groups.attach("b", "a"));
        assert!(!groups.attach("a", "a"));
        groups.0.get_mut("a").unwrap().archived = true;
        let mut restored: Projects =
            serde_json::from_value(serde_json::to_value(groups).unwrap()).unwrap();
        assert!(restored.archived("b"));
        restored.0.get_mut("b").unwrap().parent = None;
        assert!(!restored.archived("b"));
        assert_eq!(restored.root("c"), "a");
    }
    #[test]
    fn workspace_aliases_resolve_but_are_not_serialized() {
        let mut groups = Projects::default();
        assert!(groups.attach("a", "b"));
        groups.register_workspace("/workspaces/a", "a");
        assert_eq!(groups.root("/workspaces/a"), "a");
        assert!(groups.is_alias("/workspaces/a"));
        assert_eq!(groups.members("a"), vec!["b".to_string()]);
        assert_eq!(groups.folders("a"), vec!["a".to_string(), "b".to_string()]);
        let raw = serde_json::to_value(&groups).unwrap();
        assert!(raw.get("/workspaces/a").is_none());
        assert!(raw.get("a").is_some());
    }

    #[test]
    fn hidden_project_and_members_are_tracked() {
        let mut groups = Projects::default();
        assert!(groups.attach("a", "b"));
        assert!(groups.attach("a", "c"));
        assert_eq!(groups.members("a"), vec!["b".to_string(), "c".to_string()]);
        groups.delete_project("b");
        assert!(groups.hidden("a"));
        assert!(groups.hidden("c"));
        assert!(!groups.archived("a"));
    }

    #[test]
    fn explicit_unpin_overrides_legacy_pins_and_bad_rows_are_isolated() {
        let groups = Projects::from_config(&serde_json::json!({
            "pinnedProjects": ["old", "unpinned"],
            "projects": {"unpinned": {"pinned": false}, "broken": 42, "valid": {"archived": true}}
        }));
        assert!(groups.0["old"].pinned);
        assert!(!groups.0["unpinned"].pinned);
        assert!(groups.archived("valid"));
        assert!(!groups.0.contains_key("broken"));
    }

    #[test]
    fn manual_choice_overrides_age() {
        let mut groups = Projects::default();
        let now = 20 * 86_400_000;
        assert!(!groups.expanded("p", 1, now));
        assert!(groups.expanded("p", now, now));
        groups.0.entry("p".into()).or_default().collapsed = Some(false);
        assert!(groups.expanded("p", 1, now));
        assert_eq!(sort_time("prompt", 30, 10, 20), 10);
        assert_eq!(sort_time("response", 30, 10, 20), 20);
        assert_eq!(sort_time("response", 30, 10, 0), 0);
    }
}

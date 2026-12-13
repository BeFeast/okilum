//! Pure managed-workspace profile validation, persistence, and connection
//! attempt helpers below the okilum app crate (epic #3241).
use serde_json::{json, Value};
use std::{net::SocketAddr, path::PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub label: String,
    pub endpoint: SocketAddr,
    pub identity: Value,
}

impl Profile {
    pub fn from_value(value: &Value) -> Result<Self, String> {
        if value["schema"] != "okilum-workspace/v1" {
            return Err("Unsupported saved workspace. Select a brain again.".into());
        }
        let label = value["label"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_string();
        let endpoint = parse_endpoint(value["endpoint"].as_str().unwrap_or_default())?;
        let identity = value["identity"].clone();
        validate_identity(&identity)?;
        if label.is_empty() {
            return Err("A project label is required.".into());
        }
        Ok(Self {
            label,
            endpoint,
            identity,
        })
    }

    pub fn value(&self) -> Value {
        json!({"schema":"okilum-workspace/v1", "label":self.label,
            "endpoint":self.endpoint.to_string(), "identity":self.identity})
    }

    pub fn verify(&self, capabilities: &Value) -> Result<(), String> {
        if capabilities["workspace_guard"] != true || capabilities["workspace"] != self.identity {
            return Err("Backend identity does not match the saved brain. Restore its endpoint and Retry, or explicitly select another brain. No work was sent.".into());
        }
        Ok(())
    }
}

pub fn parse_endpoint(text: &str) -> Result<SocketAddr, String> {
    text.trim()
        .parse::<SocketAddr>()
        .ok()
        .filter(|e| e.ip().is_loopback())
        .ok_or_else(|| "Use a loopback backend address, for example 127.0.0.1:24161.".into())
}

pub fn validate_identity(identity: &Value) -> Result<(), String> {
    let valid = identity["brain_id"]
        .as_str()
        .is_some_and(|s| uuid::Uuid::parse_str(s).is_ok())
        && identity["root"]
            .as_str()
            .is_some_and(|s| s.starts_with('/'))
        && identity["records_dir"].as_str().is_some_and(|s| {
            !s.contains('\\')
                && s.split('/')
                    .all(|part| !part.is_empty() && !matches!(part, "." | ".."))
        })
        && identity["managed"] == true;
    if valid {
        Ok(())
    } else {
        Err("This backend does not identify a managed brain. Configure its managed root before opening it.".into())
    }
}

pub fn settings_path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        })
        .join("okilum/workspace.json")
}

pub fn save_profile(path: &std::path::Path, profile: &Profile) -> Result<(), String> {
    let parent = path.parent().ok_or("Invalid workspace settings path.")?;
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("Cannot create workspace settings: {e}"))?;
    let temporary = parent.join(format!(".workspace-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(&serde_json::to_vec_pretty(&profile.value())?)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)?;
        std::fs::File::open(parent)?.sync_all()
    })();
    let _ = std::fs::remove_file(temporary);
    result.map_err(|e: std::io::Error| format!("Workspace was not saved: {e}"))
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum EntryPage {
    #[default]
    Overview,
    Managed,
    Local,
}

/// Frozen at action time; editing a form never changes retry ownership or diagnostics.
#[derive(Clone, Debug)]
pub struct ConnectionAttempt {
    pub label: String,
    pub endpoint: String,
    pub expected: Option<Profile>,
}

impl ConnectionAttempt {
    pub fn new(
        replace: bool,
        saved: Option<&Profile>,
        label: &str,
        endpoint: &str,
    ) -> Result<Self, String> {
        if !replace {
            let saved = saved.ok_or("Select a brain first.")?.clone();
            return Ok(Self {
                label: saved.label.clone(),
                endpoint: saved.endpoint.to_string(),
                expected: Some(saved),
            });
        }
        Ok(Self {
            label: label.trim().into(),
            endpoint: endpoint.trim().into(),
            expected: None,
        })
    }

    pub fn validate(&self) -> Result<SocketAddr, String> {
        let endpoint = parse_endpoint(&self.endpoint)?;
        if self.label.is_empty() {
            return Err("Enter a project label.".into());
        }
        Ok(endpoint)
    }

    pub fn accept(&self, capabilities: &Value) -> Result<Profile, String> {
        let profile = match &self.expected {
            Some(saved) => saved.clone(),
            None => Profile {
                label: self.label.clone(),
                endpoint: self.validate()?,
                identity: capabilities["workspace"].clone(),
            },
        };
        validate_identity(&profile.identity)?;
        profile.verify(capabilities)?;
        Ok(profile)
    }

    pub fn description(&self) -> String {
        format!(
            "{}: {} · {}",
            if self.expected.is_some() {
                "Saved brain"
            } else {
                "Selected brain"
            },
            self.label,
            self.endpoint
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    fn profile() -> Profile {
        Profile {
            label: "Fixture".into(),
            endpoint: "127.0.0.1:24161".parse().unwrap(),
            identity: json!({"brain_id":"01000000-0000-4000-8000-000000000001","root":"/tmp/brain","records_dir":"records","managed":true}),
        }
    }

    #[test]
    fn retry_ignores_edited_fields_and_requires_saved_identity() {
        let saved = profile();
        let retry =
            ConnectionAttempt::new(false, Some(&saved), "", "invalid edited address").unwrap();
        assert_eq!(retry.validate().unwrap(), saved.endpoint);
        assert_eq!(retry.label, saved.label);
        assert_eq!(
            retry
                .accept(&json!({"workspace":saved.identity,"workspace_guard":true}))
                .unwrap(),
            saved
        );
        let mut other = saved.identity.clone();
        other["brain_id"] = json!("02000000-0000-4000-8000-000000000002");
        assert!(retry
            .accept(&json!({"workspace":other,"workspace_guard":true}))
            .is_err());
        assert!(retry.accept(&json!({"workspace":saved.identity})).is_err());
        assert!(ConnectionAttempt::new(false, None, "Edited", "127.0.0.1:99").is_err());
        let selection =
            ConnectionAttempt::new(true, Some(&saved), "Another", "127.0.0.1:99").unwrap();
        assert_eq!(selection.validate().unwrap().port(), 99);
        assert!(selection.expected.is_none());
        assert!(selection
            .description()
            .contains("Selected brain: Another · 127.0.0.1:99"));
        assert_eq!(
            selection
                .accept(&json!({"workspace":other,"workspace_guard":true}))
                .unwrap()
                .identity,
            other
        );
        assert!(
            ConnectionAttempt::new(true, Some(&saved), "Another", "invalid")
                .unwrap()
                .validate()
                .is_err()
        );
    }

    #[test]
    fn saved_profile_roundtrip_and_replace() {
        let path = std::env::temp_dir().join(format!(
            "okilum-profile-{}/workspace.json",
            uuid::Uuid::new_v4()
        ));
        let mut p = profile();
        save_profile(&path, &p).unwrap();
        assert_eq!(
            Profile::from_value(&serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap())
                .unwrap(),
            p
        );
        p.label = "Renamed".into();
        save_profile(&path, &p).unwrap();
        assert_eq!(
            Profile::from_value(&serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap())
                .unwrap(),
            p
        );
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn changed_identity_or_legacy_backend_is_rejected() {
        let p = profile();
        assert!(p
            .verify(&json!({"workspace":p.identity,"workspace_guard":true}))
            .is_ok());
        for field in ["root", "brain_id", "records_dir", "managed"] {
            let mut identity = p.identity.clone();
            identity[field] = json!("different");
            assert!(p
                .verify(&json!({"workspace":identity,"workspace_guard":true}))
                .is_err());
        }
        assert!(p.verify(&json!({"workspace":p.identity})).is_err());
    }

    #[test]
    fn profile_boundary_is_explicit() {
        let mut value = profile().value();
        value["endpoint"] = json!("192.0.2.1:80");
        assert!(Profile::from_value(&value).is_err());
        value = profile().value();
        value["identity"]["managed"] = json!(false);
        assert!(Profile::from_value(&value).is_err());
        value = profile().value();
        value["identity"]["root"] = json!("../unrelated");
        assert!(Profile::from_value(&value).is_err());
    }
}

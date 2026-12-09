// ONEIDE: Strip retired collaboration settings from upgraded or Zed-imported settings.json files.
use anyhow::Result;
use serde_json::{Map, Value};

use crate::migrations::migrate_settings;

pub fn remove_collab_settings(value: &mut Value) -> Result<()> {
    migrate_settings(value, &mut migrate_one)
}

fn migrate_one(settings: &mut Map<String, Value>) -> Result<()> {
    settings.remove("collaboration_panel");
    settings.remove("calls");
    settings.remove("show_call_status_icon");

    let remove_empty_file_finder = settings
        .get_mut("file_finder")
        .and_then(Value::as_object_mut)
        .is_some_and(|file_finder| {
            file_finder.remove("include_channels").is_some() && file_finder.is_empty()
        });
    if remove_empty_file_finder {
        settings.remove("file_finder");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn removes_collab_settings_across_all_scopes() {
        let legacy = json!({
            "theme": "One Dark",
            "collaboration_panel": { "dock": "left", "button": true },
            "calls": { "mute_on_join": true, "share_on_join": false },
            "show_call_status_icon": false,
            "file_finder": {
                "include_channels": true,
                "file_icons": false
            }
        });
        let mut value = json!({
            "theme": "One Dark",
            "collaboration_panel": { "dock": "left" },
            "calls": { "mute_on_join": true },
            "show_call_status_icon": true,
            "file_finder": { "include_channels": true },
            "macos": legacy,
            "preview": legacy,
            "profiles": {
                "direct": legacy,
                "wrapped": { "settings": legacy }
            }
        });

        remove_collab_settings(&mut value).expect("migration should succeed");

        assert_eq!(value["theme"], "One Dark");
        assert!(value.get("collaboration_panel").is_none());
        assert!(value.get("calls").is_none());
        assert!(value.get("show_call_status_icon").is_none());
        assert!(value.get("file_finder").is_none());

        for scope in [
            &value["macos"],
            &value["preview"],
            &value["profiles"]["direct"],
            &value["profiles"]["wrapped"]["settings"],
        ] {
            assert_eq!(
                *scope,
                json!({
                    "theme": "One Dark",
                    "file_finder": {
                        "file_icons": false
                    }
                })
            );
        }
    }

    #[test]
    fn preserves_already_empty_file_finder_object() {
        let mut value = json!({
            "file_finder": {}
        });

        remove_collab_settings(&mut value).expect("migration should succeed");

        assert_eq!(value, json!({ "file_finder": {} }));
    }
}

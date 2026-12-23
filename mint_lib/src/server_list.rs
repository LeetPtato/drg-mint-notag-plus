use serde::{Deserialize, Serialize};

pub const ENTRY: &str = "mint-server.json";

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ServerConfig {
    #[serde(default)]
    pub enable_modded_tag: bool,
    pub mods: String,
}

#[derive(Serialize, Deserialize)]
struct JsonMod {
    name: String,
    version: String,
    category: i32,
}

impl ServerConfig {
    // Upstream MINT packs all names into a single entry in the game's Mods array.
    pub fn new(enable_modded_tag: bool, mods: impl Iterator<Item = (char, String)>) -> Self {
        let mut name = format!("mint;{}", env!("CARGO_PKG_VERSION"));
        for (approval, title) in mods {
            name.push(';');
            name.push(approval);
            name.push(';');
            name.extend(title.chars().filter(|&c| c != ';' && c != '\0'));
        }
        let mods = serde_json::to_string(&[JsonMod {
            name,
            version: "mint".into(),
            category: 0,
        }])
        .unwrap();
        Self {
            enable_modded_tag,
            mods,
        }
    }

    pub fn from_pak(reader: &mut (impl std::io::Read + std::io::Seek)) -> anyhow::Result<Self> {
        let pak = repak::PakBuilder::new().reader(reader)?;
        Ok(serde_json::from_slice(&pak.get(ENTRY, reader)?)?)
    }
}

pub fn names(json: &str) -> Vec<String> {
    serde_json::from_str::<Vec<JsonMod>>(json)
        .unwrap_or_default()
        .into_iter()
        .map(|m| m.name)
        .filter(|name| !name.contains('\0'))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn toggle_only_affects_prefix_policy() {
        let mods = [('S', "Ice;雪".to_string()), ('V', "Audio".to_string())];
        let off = ServerConfig::new(false, mods.clone().into_iter());
        let on = ServerConfig::new(true, mods.into_iter());
        assert_eq!(off.mods, on.mods);
        assert_eq!(
            names(&on.mods),
            [format!(
                "mint;{};S;Ice雪;V;Audio",
                env!("CARGO_PKG_VERSION")
            )]
        );
        for config in [off, on] {
            let mut data = Cursor::new(Vec::new());
            let mut pak = repak::PakBuilder::new().writer(
                &mut data,
                repak::Version::V11,
                "../../../".into(),
                None,
            );
            pak.write_file(ENTRY, serde_json::to_vec(&config).unwrap())
                .unwrap();
            pak.write_index().unwrap();
            data.set_position(0);
            let decoded = ServerConfig::from_pak(&mut data).unwrap();
            assert_eq!(decoded.enable_modded_tag, config.enable_modded_tag);
            assert_eq!(decoded.mods, config.mods);
        }
    }

    #[test]
    fn ordinary_and_invalid_sessions() {
        assert_eq!(
            names(
                r#"[{"name":"A","version":"1","category":1},{"name":"B","version":"2","category":2}]"#
            ),
            ["A", "B"]
        );
        for input in [
            "[]",
            "null",
            "[",
            r#"[{"name":"bad\u0000name","version":"1","category":1}]"#,
        ] {
            assert!(names(input).is_empty());
        }
    }
}

//! Local-owner grants, not part of the Lua install, export or pairing API.
use crate::model::{CustomTile, TileMethod};
use luma_widget_runtime::Line;
use serde::Deserialize;
use std::{env, fs::File, io::Read};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    widget: u32,
    revision: String,
    action: String,
    endpoint_id: String,
    url: String,
    method: TileMethod,
}

#[derive(Default)]
pub struct Bindings(Vec<Binding>);

impl Bindings {
    pub fn parse(input: &[u8]) -> Option<Self> {
        let bindings: Vec<Binding> = serde_json::from_slice(input).ok()?;
        (bindings.len() <= 32).then_some(Self(bindings))
    }

    pub fn load() -> Self {
        let Some(path) = env::var_os("LUMA_LOCAL_WIDGET_ACTIONS") else {
            return Self::default();
        };
        let load = || {
            let file = File::open(path).ok()?;
            let metadata = file.metadata().ok()?;
            if !metadata.is_file() || metadata.len() > 16384 {
                return None;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if metadata.permissions().mode() & 0o077 != 0 {
                    return None;
                }
            }
            let mut input = Vec::new();
            file.take(16385).read_to_end(&mut input).ok()?;
            if input.len() > 16384 {
                return None;
            }
            Self::parse(&input)
        };
        load().unwrap_or_else(|| {
            eprintln!("Luma: invalid local widget action grants; all widget actions disabled");
            Self::default()
        })
    }
}

pub fn resolve<'a>(
    bindings: &Bindings,
    tiles: &'a [CustomTile],
    widget: u32,
    revision: &str,
    rows: &[Line],
    action: &str,
) -> Option<&'a CustomTile> {
    // Ambiguous aliases are not actionable. A nested/display-only row cannot act.
    let mut matching_rows = rows.iter().filter_map(|line| match line {
        Line::Row(row) if row.action.as_deref() == Some(action) => Some(row),
        _ => None,
    });
    if matching_rows.next()?.action_disabled || matching_rows.next().is_some() {
        return None;
    }
    let mut matching_bindings = bindings.0.iter().filter(|binding| {
        binding.widget == widget && binding.revision == revision && binding.action == action
    });
    let binding = matching_bindings.next()?;
    if matching_bindings.next().is_some() {
        return None;
    }
    tiles.iter().find(|tile| {
        tile.id == binding.endpoint_id && tile.url == binding.url && tile.method == binding.method
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use luma_widget_runtime::Row;

    fn row(name: &str, disabled: bool) -> Line {
        Line::Row(Row {
            action: Some(name.to_owned()),
            action_disabled: disabled,
            action_width: None,
            top: None,
            left: 0.,
            gap: 0.,
            fit: false,
            center: false,
            items: vec![],
        })
    }

    #[test]
    fn only_matching_revision_row_and_unchanged_endpoint_resolve() {
        let grant = r#"{"widget":7,"revision":"r1","action":"desk","endpoint_id":"e1",
                       "url":"http://192.168.0.2/mock","method":"POST"}"#;
        let binding = || serde_json::from_str(grant).unwrap();
        let bindings = Bindings(vec![binding()]);
        let tiles = [CustomTile {
            id: "e1".into(),
            url: "http://192.168.0.2/mock".into(),
            method: TileMethod::Post,
            ..Default::default()
        }];
        let rows = [row("desk", false)];
        assert_eq!(
            resolve(&bindings, &tiles, 7, "r1", &rows, "desk"),
            Some(&tiles[0])
        );
        assert!(resolve(&Bindings::default(), &tiles, 7, "r1", &rows, "desk").is_none());
        assert!(resolve(&bindings, &tiles, 8, "r1", &rows, "desk").is_none());
        assert!(resolve(&bindings, &tiles, 7, "r2", &rows, "desk").is_none());
        assert!(resolve(&bindings, &tiles, 7, "r1", &rows, "other").is_none());
        assert!(resolve(&bindings, &tiles, 7, "r1", &[row("desk", true)], "desk").is_none());
        assert!(
            resolve(
                &bindings,
                &tiles,
                7,
                "r1",
                &[row("desk", false), row("desk", false)],
                "desk"
            )
            .is_none()
        );
        assert!(
            resolve(
                &Bindings(vec![binding(), binding()]),
                &tiles,
                7,
                "r1",
                &rows,
                "desk"
            )
            .is_none()
        );
        let edited = [CustomTile {
            method: TileMethod::Get,
            ..tiles[0].clone()
        }];
        assert!(resolve(&bindings, &edited, 7, "r1", &rows, "desk").is_none());
        let edited = [CustomTile {
            url: "http://192.168.0.3/mock".into(),
            ..tiles[0].clone()
        }];
        assert!(resolve(&bindings, &edited, 7, "r1", &rows, "desk").is_none());
    }
}

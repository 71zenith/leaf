use super::*;

/// Every delegated section Default must serialize back to exactly
/// the embedded TOML subsection — this is the drift guard that
/// keeps defaults/config.toml the single source of truth.
fn assert_matches<T>(path: &[&str], value: &T)
where
    T: Serialize,
{
    let mut want = embedded_defaults_value().clone();
    for key in path {
        want = want.get(*key).expect("section present").clone();
    }
    let got = toml::Value::try_from(value).expect("section serializes");
    // TOML floats are f64; struct fields are f32 — compare after
    // f32-normalizing both sides so representation noise (0.1 vs
    // 0.10000000149011612) doesn't read as drift.
    fn normalize(v: &toml::Value) -> toml::Value {
        match v {
            toml::Value::Float(f) => toml::Value::Float((*f as f32) as f64),
            toml::Value::Array(a) => toml::Value::Array(a.iter().map(normalize).collect()),
            toml::Value::Table(t) => {
                toml::Value::Table(t.iter().map(|(k, v)| (k.clone(), normalize(v))).collect())
            }
            other => other.clone(),
        }
    }
    assert_eq!(
        normalize(&got),
        normalize(&want),
        "section {path:?} default drifted from TOML"
    );
}

#[test]
fn section_defaults_match_embedded_toml() {
    assert_matches(&["general"], &GeneralConfig::default());
    assert_matches(&["view"], &ViewConfig::default());
    assert_matches(&["search"], &SearchConfig::default());
    assert_matches(&["magnify"], &MagnifyConfig::default());
    assert_matches(&["picker"], &PickerConfig::default());
    assert_matches(&["window"], &WindowConfig::default());
    assert_matches(&["epub"], &EpubConfig::default());
    assert_matches(&["render"], &RenderConfig::default());
    assert_matches(&["calibre"], &CalibreConfig::default());
    assert_matches(&["discord"], &DiscordConfig::default());
    assert_matches(&["analytics"], &AnalyticsConfig::default());
    assert_matches(&["dict"], &DictConfig::default());
    assert_matches(&["floats"], &FloatsConfig::default());
    assert_matches(&["theme", "font_sizes"], &FontSizes::default());
    assert_matches(&["welcome"], &WelcomeConfig::default());
    assert_matches(&["mouse"], &MouseConfig::default());
    // ThemeConfig delegates to [theme]; palette/font_sizes fill
    // from their own defaults, so check the TOML-owned scalars.
    let theme = ThemeConfig::default();
    let embedded_theme = embedded_defaults_value()
        .get("theme")
        .expect("embedded [theme] section");
    assert_eq!(
        theme.name,
        embedded_theme["name"].as_str().expect("theme.name in TOML")
    );
    assert_eq!(
        theme.font_family,
        embedded_theme["font_family"]
            .as_str()
            .expect("theme.font_family in TOML")
    );
    assert_eq!(
        theme.font_path.as_deref(),
        embedded_theme["font_path"].as_str()
    );
}

#[test]
fn unbind_of_mouse_and_welcome_keys_backfills_defaults() {
    // mouse/welcome delegate to section_default, so a key deleted
    // by `{unbind = true}` must refill from defaults, not error.
    let cfg = Config::from_toml_str(
        Some(
            "[mouse]\nclick_drag_px = { unbind = true }\n\
              [welcome]\nmessage = { unbind = true }\n",
        ),
        None,
    )
    .expect("unbound delegated keys backfill");
    assert_eq!(
        cfg.raw.mouse.click_drag_px,
        MouseConfig::default().click_drag_px
    );
    assert_eq!(cfg.raw.welcome.message, WelcomeConfig::default().message);
}

#[test]
fn non_finite_fallback_comes_from_toml_defaults() {
    let cfg = Config::from_toml_str(Some("[dict]\nfloat_max_width = inf\n"), None)
        .expect("inf parses, sanitize replaces it");
    assert_eq!(
        cfg.raw.dict.float_max_width,
        DictConfig::default().float_max_width
    );
}

#[test]
fn toast_position_parses_corners_and_rejects_unknown() {
    assert_eq!(
        Config::default().raw.general.toast_position,
        ToastPosition::TopRight
    );
    for (toml_value, want) in [
        ("top-right", ToastPosition::TopRight),
        ("top-left", ToastPosition::TopLeft),
        ("bottom-right", ToastPosition::BottomRight),
        ("bottom-left", ToastPosition::BottomLeft),
    ] {
        let user = format!("[general]\ntoast_position = \"{toml_value}\"\n");
        let cfg = Config::from_toml_str(Some(&user), None).expect("corner parses");
        assert_eq!(cfg.raw.general.toast_position, want);
    }
    assert!(Config::from_toml_str(Some("[general]\ntoast_position = \"middle\"\n"), None).is_err());
}

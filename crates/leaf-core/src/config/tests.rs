use super::*;

/// Every delegated section `Default` must serialize back to its embedded TOML
/// subsection; this guards against drift from the single source of defaults.
fn assert_matches<T>(path: &[&str], value: &T)
where
    T: Serialize,
{
    let mut want = embedded_defaults_value().clone();
    for key in path {
        want = want.get(*key).expect("section present").clone();
    }
    let got = toml::Value::try_from(value).expect("section serializes");
    // TOML floats are f64, fields f32: normalize both so representation noise is not drift.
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
    assert_matches(&["page_map"], &PageMapConfig::default());
    assert_matches(&["picker"], &PickerConfig::default());
    assert_matches(&["window"], &WindowConfig::default());
    assert_matches(&["epub"], &EpubConfig::default());
    assert_matches(&["render"], &RenderConfig::default());
    assert_matches(&["calibre"], &CalibreConfig::default());
    assert_matches(&["discord"], &DiscordConfig::default());
    assert_matches(&["session"], &SessionConfig::default());
    assert_matches(&["dict"], &DictConfig::default());
    assert_matches(&["theme", "font_sizes"], &FontSizes::default());
    assert_matches(&["welcome"], &WelcomeConfig::default());
    assert_matches(&["mouse"], &MouseConfig::default());
    // ThemeConfig delegates [theme] scalars; palette/font_sizes have their own defaults.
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
    // Delegated sections must refill keys removed by `{unbind = true}` from defaults.
    let cfg = Config::from_toml_str(
        Some(
            "[mouse]\nright_click = { unbind = true }\n\
              [welcome]\nmessage = { unbind = true }\n",
        ),
        None,
    )
    .expect("unbound delegated keys backfill");
    assert_eq!(
        cfg.raw.mouse.right_click,
        MouseConfig::default().right_click
    );
    assert_eq!(cfg.raw.welcome.message, WelcomeConfig::default().message);
}

#[test]
fn non_finite_fallback_comes_from_toml_defaults() {
    let cfg = Config::from_toml_str(Some("[magnify]\nwidth = inf\n"), None)
        .expect("inf parses, sanitize replaces it");
    assert_eq!(cfg.raw.magnify.width, MagnifyConfig::default().width);
}

#[test]
fn toast_position_parses_corners_and_rejects_unknown() {
    assert_eq!(
        Config::default().raw.general.toast_position,
        ToastPosition::BottomRight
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

#[test]
fn auto_scroll_and_cursor_hide_defaults_clamp() {
    let defaults = Config::default();
    assert!(defaults.raw.general.auto_hide_cursor);
    assert_eq!(defaults.raw.general.cursor_hide_delay_ms, 2000);
    assert_eq!(defaults.raw.view.auto_scroll_speed_px, 45.0);
    assert_eq!(defaults.raw.view.auto_scroll_step_px, 15.0);

    let cfg = Config::from_toml_str(
        Some(
            "[general]\ncursor_hide_delay_ms = 999999\n\
             [view]\nauto_scroll_speed_px = 5000.0\nauto_scroll_step_px = -5.0\n",
        ),
        None,
    )
    .expect("clamped config parses");
    assert_eq!(cfg.raw.general.cursor_hide_delay_ms, 60_000);
    assert_eq!(cfg.raw.view.auto_scroll_speed_px, 1000.0);
    assert_eq!(cfg.raw.view.auto_scroll_step_px, 1.0);
}

#[test]
fn theme_name_rejects_traversal_and_trailing_slash() {
    let dir = tempfile::tempdir().expect("tempdir");
    let themes = dir.path().join("themes");
    std::fs::create_dir_all(themes.join("foo")).expect("mkdir");
    std::fs::write(dir.path().join("evil.toml"), "base00 = \"#ff0000\"\n").expect("write evil");
    std::fs::write(themes.join("foo/.toml"), "base00 = \"#00ff00\"\n").expect("write nested");

    for bad in ["../evil", "foo/", "foo/.", "", "/tmp/evil"] {
        let toml = format!("[theme]\nname = \"{bad}\"\n");
        let cfg = Config::from_toml_str(Some(&toml), Some(dir.path())).expect("config parses");
        assert_eq!(
            cfg.raw.theme.palette.base00,
            Config::default().raw.theme.palette.base00,
            "theme name {bad:?} must not load external/nested file"
        );
    }
}

#[test]
fn expand_tilde_strips_extra_leading_slashes() {
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        assert_eq!(
            expand_tilde(Path::new("~//etc/passwd")),
            Path::new(&home).join("etc/passwd")
        );
        assert_eq!(expand_tilde(Path::new("~/")), Path::new(&home));
    }
}

#[test]
fn epub_user_css_strips_newlines_from_font_family() {
    let cfg = EpubConfig {
        font_family: "Serif\"\n} body { color: red; } /*".to_owned(),
        ..EpubConfig::default()
    };
    let css = cfg.build_user_css();
    assert!(!css.contains("Serif\"\n"));
    assert!(css.contains("font-family: \"Serif\\\""));
}

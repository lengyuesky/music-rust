use lxsc_proto::{
    HandshakeResponse, Lyrics, Manifest, ValidationError, base64_decoded_len, host, source,
    validate_entry_path, validate_field_key, validate_handle, validate_platform_id,
    validate_plugin_id, validate_root_path, validate_segment, validate_track_key, validate_version,
};
use serde_json::{Value, json};

#[test]
fn identifiers_match_the_documented_ascii_ranges() {
    assert!(validate_plugin_id("lx"));
    assert!(validate_plugin_id("host-helper"));
    assert!(validate_plugin_id("web-addon"));
    assert!(validate_plugin_id(&"a".repeat(32)));
    for value in [
        "",
        "x",
        "LX",
        "0x",
        "a_b",
        "a汉",
        "host",
        "web",
        &"a".repeat(33),
    ] {
        assert!(!validate_plugin_id(value), "{value}");
    }
    assert!(validate_segment("a"));
    assert!(validate_segment("subsonic-2"));
    assert!(!validate_segment("/rest"));
    assert!(validate_platform_id("x2"));
    assert!(validate_platform_id(&"a".repeat(8)));
    assert!(!validate_platform_id(&"a".repeat(9)));
    assert!(!validate_platform_id("a-b"));
    assert!(validate_field_key("apiKey_2"));
    assert!(validate_field_key(&"X".repeat(64)));
    assert!(!validate_field_key("_key"));
    assert!(!validate_field_key(&"X".repeat(65)));
    assert!(validate_handle("_"));
    assert!(validate_handle("r1A_-"));
    assert!(validate_handle(&"h".repeat(64)));
    for value in [
        "",
        ".",
        "..",
        "r1.A_-",
        "a/b",
        "a%2fb",
        "汉",
        &"h".repeat(65),
    ] {
        assert!(!validate_handle(value), "{value}");
    }
    assert!(validate_track_key("a_B-9"));
    assert!(validate_track_key(&"x".repeat(128)));
    assert!(!validate_track_key(&"x".repeat(129)));
    assert!(!validate_track_key("a.b"));
}

#[test]
fn path_and_semver_syntax() {
    assert!(validate_entry_path("bin/linux-arm64/run"));
    assert!(validate_entry_path("./bin/run"));
    for value in [
        "",
        "bin/",
        "bin/.",
        "../run",
        "bin/../run",
        "/bin/run",
        "C:/run",
        "bin\\run",
        "bin/\0run",
    ] {
        assert!(!validate_entry_path(value), "{value:?}");
    }
    assert!(validate_root_path("/rest"));
    assert!(validate_root_path("/api/client-v2"));
    for value in [
        "rest",
        "/",
        "/rest/",
        "//rest",
        "/rest//api",
        "/rest/../api",
        "/rest/%61pi",
        "/rest?key=1",
        "/rest#fragment",
        "/音乐",
        "/x y",
    ] {
        assert!(!validate_root_path(value), "{value}");
    }
    for value in [
        "0.1.0",
        "1.2.3-alpha.1+build.001",
        "1.2.3-01may",
        "10000000000000000000000.0.0",
    ] {
        assert!(validate_version(value), "{value}");
    }
    for value in [
        "",
        "v1.2.3",
        "1.2",
        "1.2.3.4",
        "01.2.3",
        "1.2.3-001",
        "1.2.3-a..b",
        "1.2.3+",
        "1.2.3+x+y",
    ] {
        assert!(!validate_version(value), "{value}");
    }
}

fn base_manifest() -> Value {
    json!({"id":"meta","name":"示例","version":"1.0.0","kind":"platform","protocol":1,
        "description":"平台示例","entry":{"linux-amd64":"bin/run"},"settings":[],
        "platform":{"platforms":[{"id":"wy","name":"网易云","capabilities":["search.tracks","track"]}]}})
}

fn validate_manifest(document: Value) -> Result<(), ValidationError> {
    serde_json::from_value::<Manifest>(document)
        .unwrap()
        .validate()
}

#[test]
fn manifest_rejects_reserved_plugin_ids() {
    for id in ["host", "web"] {
        let mut document = base_manifest();
        document["id"] = json!(id);
        let error = validate_manifest(document).unwrap_err();
        assert_eq!(error.field, "id");
        assert!(error.message.contains("保留字"));
    }
}

#[test]
fn manifest_rejects_kind_entry_capability_and_form_inconsistencies() {
    validate_manifest(base_manifest()).unwrap();
    let mut bad = base_manifest();
    bad["protocol"] = json!(2);
    assert_eq!(validate_manifest(bad).unwrap_err().field, "protocol");

    let mut bad = base_manifest();
    bad["source"] =
        json!({"role":"normal","instances":"single","instance":{"payload":null,"fields":[]}});
    assert_eq!(validate_manifest(bad).unwrap_err().field, "kind");

    let mut bad = base_manifest();
    bad["entry"]["linux-amd64"] = json!("../../run");
    assert_eq!(
        validate_manifest(bad).unwrap_err().field,
        "entry.linux-amd64"
    );
    let mut bad = base_manifest();
    bad["entry"] = json!({"linux-riscv64":"bin/run"});
    assert_eq!(validate_manifest(bad).unwrap_err().field, "entry");

    let mut bad = base_manifest();
    bad["platform"]["platforms"][0]["capabilities"] = json!(["track"]);
    assert_eq!(
        validate_manifest(bad).unwrap_err().field,
        "platform.platforms[0].capabilities"
    );

    let mut bad = base_manifest();
    bad["settings"] = json!([{ "key":"apiKey","label":"错误示例","type":"boolean","required":true,"default":"字符串" }]);
    assert_eq!(
        validate_manifest(bad).unwrap_err().field,
        "settings[0].default"
    );

    let mut bad = base_manifest();
    bad["settings"] = json!([{ "key":"volume","label":"取值反转","type":"number","required":true,
        "default":null,"min":9007199254740993_u64,"max":9007199254740992_u64 }]);
    assert_eq!(validate_manifest(bad).unwrap_err().field, "settings[0].min");

    let mut extended = base_manifest();
    extended["unknownFuture"] = json!(true);
    extended["platform"]["platforms"][0]["unknownFuture"] = json!("新字段");
    let manifest: Manifest = serde_json::from_value(extended).unwrap();
    let mut handshake = HandshakeResponse::from(&manifest);
    assert_eq!(serde_json::to_value(&manifest).unwrap(), base_manifest());
    handshake.id = "other".into();
    assert_eq!(
        handshake.validate_against(&manifest).unwrap_err().field,
        "id"
    );
}

#[test]
fn one_cover_target_is_required_but_future_fields_are_ignored() {
    let decoded: host::CoverPrepareRequest = serde_json::from_value(json!({
        "userId":1,"target":{"trackId":"tr-wy-1","futureHint":"保留兼容性"}
    }))
    .unwrap();
    let reencoded = serde_json::to_value(decoded).unwrap();
    assert_eq!(
        reencoded,
        json!({"userId":1,"target":{"trackId":"tr-wy-1"}})
    );
    for target in [
        json!({}),
        json!(["tr-wy-1"]),
        json!({"coverId":null}),
        json!({"coverId":"abc","boardId":"lb-wy-2"}),
        json!({"coverId":"abc","boardId":null}),
    ] {
        assert!(serde_json::from_value::<host::CoverTarget>(target).is_err());
    }
    assert!(serde_json::from_str::<host::CoverTarget>(r#"{"coverId":"a","coverId":"b"}"#).is_err());
}

#[test]
fn response_invariants_and_wire_limits() {
    assert_eq!(base64_decoded_len(""), Some(0));
    assert_eq!(base64_decoded_len("Zg=="), Some(1));
    assert_eq!(base64_decoded_len("Zm8="), Some(2));
    assert_eq!(base64_decoded_len("Zm9v"), Some(3));
    for value in ["=", "====", "Zm9v\n", "Zg", "Zh==", "Zm9=", "_w==", "Z=g="] {
        assert_eq!(base64_decoded_len(value), None, "{value:?}");
    }
    let lyrics = Lyrics {
        lyric: String::new(),
        tlyric: None,
        rlyric: None,
        lxlyric: None,
    };
    assert!(lyrics.validate().is_err());
    assert!(
        Lyrics {
            lxlyric: Some("[0,1]测".into()),
            ..lyrics
        }
        .validate()
        .is_ok()
    );
    for url in [
        "file:///test",
        "https:///test",
        "http://:443/",
        "https://example.invalid/test path",
        "https://",
    ] {
        assert!(
            source::MusicUrlResponse {
                url: url.into(),
                quality: None
            }
            .validate()
            .is_err()
        );
    }
    let prefix = "https://example.invalid/";
    let url = format!("{prefix}{}", "x".repeat(2048 - prefix.len()));
    assert!(
        source::MusicUrlResponse {
            url: url.clone(),
            quality: None
        }
        .validate()
        .is_ok()
    );
    assert!(
        source::MusicUrlResponse {
            url: format!("{url}x"),
            quality: None
        }
        .validate()
        .is_err()
    );
    assert!(!host::validate_storage_key(""));
    assert!(host::validate_storage_key(&format!("{}x", "界".repeat(85))));
    assert!(!host::validate_storage_key(&"界".repeat(86)));
    let mut item = host::StoragePutItem {
        key: "key".into(),
        value: Value::String("x".repeat(host::STORAGE_VALUE_MAX_BYTES - 2)),
        ttl_ms: None,
    };
    item.validate().unwrap();
    item.value = Value::String("x".repeat(host::STORAGE_VALUE_MAX_BYTES - 1));
    assert_eq!(item.validate().unwrap_err().field, "value");
}

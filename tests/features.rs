use std::collections::{BTreeSet, HashSet};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

use mint::bitfix;
use mint::mod_lints::{run_lints, LintId};
use mint::packages::{self, ExportFormat};
use mint::providers::{ModInfo, ModResolution, ModSpecification, ResolvableStatus};
use mint::rogue_core::{
    audio_pak_filename, integrate_rogue_core, is_audio_only_pak, is_rogue_core_pak,
    uninstall_rogue_core, RcIntegrateOptions,
};
use mint::state::installation_state::{self, InstallSyncStatus};
use mint::state::local_mods;
use mint::state::{
    new_id, MemberOverrides, ModConfig, ModData_v0_2_0 as ModData, ModGroup, ModOrGroup,
    ModProfile_v0_2_0 as ModProfile, State, VersionAnnotatedConfig, VersionAnnotatedModData,
};
use mint::ue4ss;
use mint::Dirs;
use mint_lib::{DRGInstallation, DRGInstallationType, GameMode, RcInstallation};
use zip::write::FileOptions;
use zip::ZipWriter;

fn mk_fake_pe_dll_x64() -> Vec<u8> {
    let mut b = vec![0u8; 0x100];
    b[0..2].copy_from_slice(b"MZ");
    let e_lfanew: u32 = 0x80;
    b[0x3C..0x40].copy_from_slice(&e_lfanew.to_le_bytes());
    let pe = e_lfanew as usize;
    b[pe..pe + 4].copy_from_slice(b"PE\0\0");
    // IMAGE_FILE_MACHINE_AMD64 (0x8664)
    b[pe + 4..pe + 6].copy_from_slice(&0x8664u16.to_le_bytes());
    // IMAGE_FILE_DLL (0x2000) | IMAGE_FILE_EXECUTABLE_IMAGE (0x0002)
    b[pe + 22..pe + 24].copy_from_slice(&0x2002u16.to_le_bytes());
    b
}

fn mk_zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let opts = FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in entries {
            zip.start_file(*name, opts).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
    }
    cursor.into_inner()
}

fn mk_pak_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    let mut writer = repak::PakBuilder::new().writer(
        &mut cursor,
        repak::Version::V11,
        "../../../".to_string(),
        None,
    );
    for (name, data) in entries {
        writer.write_file(name, data).unwrap();
    }
    writer.write_index().unwrap();
    cursor.into_inner()
}

fn mk_valid_rc_cooked_asset_registry() -> Vec<u8> {
    const GUID: [u8; 16] = [
        0xe7, 0x9e, 0x7f, 0x71, 0x3a, 0x49, 0xb0, 0xe9, 0x32, 0x91, 0xb3, 0x88, 0x07, 0x81, 0x38,
        0x1b,
    ];
    let mut bytes = GUID.to_vec();
    for word in [21u32, 1, 1, 1, 0, 0, 0, 0] {
        bytes.extend(word.to_le_bytes());
    }
    bytes.extend([0, 1, b'A']);
    bytes.extend(0x1234_5679_u32.to_le_bytes());
    bytes.extend([0u8; 48]);
    for word in [0x8765_4321u32, 1] {
        bytes.extend(word.to_le_bytes());
    }
    for word in [0u32; 10] {
        bytes.extend(word.to_le_bytes());
    }
    for word in [4u32, 0, 0, 0] {
        bytes.extend(word.to_le_bytes());
    }
    bytes
}

fn mk_mod_info(name: &str, url: &str) -> ModInfo {
    let spec = ModSpecification::new(url.to_string());
    ModInfo {
        provider: "file",
        name: name.to_string(),
        spec,
        versions: Vec::new(),
        resolution: ModResolution {
            url: url.to_string(),
            status: ResolvableStatus::Resolvable,
        },
        suggested_require: false,
        suggested_dependencies: Vec::new(),
        modio_tags: None,
        modio_id: None,
        last_updated: None,
    }
}

fn mk_mock_ue4ssl_zip(path: &Path, dwmapi_bytes: &[u8]) {
    let zip_bytes = mk_zip_bytes(&[
        ("dwmapi.dll", dwmapi_bytes),
        ("ue4ss/UE4SSL.dll", b"fake-ue4ssl"),
        ("ue4ss/mods/UE4SSL.JavaScript/main.dll", b"fake-js-dll"),
        (
            "ue4ss/mods/UE4SSL.JavaScript.Framework/js/main.js",
            b"// framework",
        ),
    ]);
    std::fs::write(path, zip_bytes).unwrap();
}

#[test]
fn config_defaults_and_legacy_mod_data_compat() {
    let cfg = VersionAnnotatedConfig::default();
    assert!(!cfg.enable_modded_tag);
    assert!(!cfg.auto_move_local_mods);
    assert!(cfg.ue4ss_enabled);
    assert!(!cfg.bitfix_enabled);
    assert_eq!(cfg.active_game, GameMode::Drg);
    assert!(cfg.local_mods_dir.is_none());

    // Legacy 0.2.0 mod_data without id / member_overrides / bitfix_scripts must deserialize cleanly.
    let legacy_json = r#"{
        "version": "0.2.0",
        "active_profile": "default",
        "profiles": {
            "default": {
                "mods": [
                    { "spec": { "url": "https://mod.io/g/drg/m/foo#1" }, "required": false, "enabled": true },
                    { "group_name": "shared", "enabled": true }
                ]
            }
        },
        "groups": {
            "shared": {
                "mods": [
                    { "spec": { "url": "https://mod.io/g/drg/m/bar#2" }, "required": false, "enabled": true }
                ]
            }
        }
    }"#;
    let parsed: VersionAnnotatedModData = serde_json::from_str(legacy_json).unwrap();
    let mut enabled = Vec::new();
    parsed.for_each_enabled_mod("default", |mc| enabled.push(mc.spec.url.clone()));
    assert_eq!(enabled.len(), 2);

    // State keeps DRG and Rogue Core mod data strictly isolated.
    let tmp = tempfile::tempdir().unwrap();
    let dirs = Dirs::from_path(tmp.path()).unwrap();
    let mut state = State::init(dirs).unwrap();
    state.mod_data.profiles.get_mut("default").unwrap().mods.push(
        ModOrGroup::Individual(ModConfig::new(
            ModSpecification::new("https://mod.io/g/drg/m/drg-only#10".to_string()),
            false,
        )),
    );
    state.mod_data.save().unwrap();
    state.rc_mod_data.profiles.get_mut("default").unwrap().mods.push(
        ModOrGroup::Individual(ModConfig::new(
            ModSpecification::new("https://mod.io/g/drg/m/rc-only#20".to_string()),
            false,
        )),
    );
    state.rc_mod_data.save().unwrap();
    assert!(tmp.path().join("config/mod_data.json").is_file());
    assert!(tmp.path().join("config/mod_data_rogue_core.json").is_file());
    assert_eq!(state.mod_data.profiles["default"].mods.len(), 1);
    assert_eq!(state.rc_mod_data.profiles["default"].mods.len(), 1);
}

#[test]
fn local_mods_relocation_dedup_collision_and_consolidation() {
    let tmp = tempfile::tempdir().unwrap();
    let src_dir = tmp.path().join("downloads");
    let custom_dir = tmp.path().join("custom_mods");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&custom_dir).unwrap();

    // 1. Move a file into target_dir.
    let f1 = src_dir.join("CoolMod.pak");
    std::fs::write(&f1, b"payload-v1").unwrap();
    let moved = local_mods::relocate_dropped_paths(&[f1.clone()], &custom_dir).unwrap();
    assert_eq!(moved[0], custom_dir.join("CoolMod.pak"));
    assert!(!f1.exists());
    assert_eq!(std::fs::read(&moved[0]).unwrap(), b"payload-v1");

    // 2. Dropping a file already inside target_dir is a no-op.
    let same = local_mods::relocate_dropped_paths(&[moved[0].clone()], &custom_dir).unwrap();
    assert_eq!(same[0], moved[0]);

    // 3. Dropping an identical-content duplicate reuses destination and deletes redundant source.
    let dup = src_dir.join("CoolMod.pak");
    std::fs::write(&dup, b"payload-v1").unwrap();
    let reused = local_mods::relocate_dropped_paths(&[dup.clone()], &custom_dir).unwrap();
    assert_eq!(reused[0], custom_dir.join("CoolMod.pak"));
    assert!(!dup.exists());

    // 4. Dropping same filename with different bytes disambiguates as "CoolMod (2).pak".
    let diff = src_dir.join("CoolMod.pak");
    std::fs::write(&diff, b"payload-v2-different").unwrap();
    let renamed = local_mods::relocate_dropped_paths(&[diff.clone()], &custom_dir).unwrap();
    assert_eq!(renamed[0], custom_dir.join("CoolMod (2).pak"));
    assert!(!diff.exists());

    // 5. Unpacked mod folder relocation.
    let unpacked = src_dir.join("MyUnpacked");
    std::fs::create_dir_all(unpacked.join("Content")).unwrap();
    std::fs::write(unpacked.join("Content/Test.uasset"), b"uasset").unwrap();
    let moved_dir = local_mods::relocate_dropped_paths(&[unpacked.clone()], &custom_dir).unwrap();
    assert_eq!(moved_dir[0], custom_dir.join("MyUnpacked"));
    assert!(!unpacked.exists());
    assert!(moved_dir[0].join("Content/Test.uasset").is_file());

    // 6. Consolidation moves referenced external local mods into default appdata/local_mods and rewrites URLs.
    let app_tmp = tempfile::tempdir().unwrap();
    let dirs = Dirs::from_path(app_tmp.path()).unwrap();
    let mut state = State::init(dirs).unwrap();
    let ext_mod = src_dir.join("External.zip");
    std::fs::write(&ext_mod, b"ext-zip").unwrap();
    state
        .mod_data
        .profiles
        .get_mut("default")
        .unwrap()
        .mods
        .push(ModOrGroup::Individual(ModConfig::new(
            ModSpecification::new(ext_mod.to_string_lossy().to_string()),
            false,
        )));
    let plan = local_mods::plan_consolidation(&state);
    assert_eq!(plan.len(), 1);
    let count = local_mods::execute_consolidation(&mut state).unwrap();
    assert_eq!(count, 1);
    let expected = state.default_local_mods_dir().join("External.zip");
    assert!(expected.is_file());
    assert!(!ext_mod.exists());
    if let ModOrGroup::Individual(mc) = &state.mod_data.profiles["default"].mods[0] {
        assert_eq!(PathBuf::from(&mc.spec.url), expected);
    } else {
        panic!("expected individual mod");
    }
}

#[test]
fn ue4ss_antilag_mixed_zip_drg_season7_and_cleanup() {
    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("FSD/Binaries/Win64");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let ue4ssl_zip = tmp.path().join("UE4SSL.zip");
    mk_mock_ue4ssl_zip(&ue4ssl_zip, b"mock-dwmapi-v1");

    // Pre-existing user root UE4SS-settings.ini must be used as seed and never deleted.
    let root_ini = bin_dir.join("UE4SS-settings.ini");
    std::fs::write(&root_ini, "[General]\nCustomUserKey = 42\n[Hooks]\nHookUFunctionBind = 1\n").unwrap();

    // Synthetic mixed Anti-Lag archive: AntiLag.pak + dll/main.dll + js/main.js + docs.
    let inner_pak = mk_pak_bytes(&[("FSD/Content/AntiLag/Data.uasset", b"antilag-asset")]);
    let dll = mk_fake_pe_dll_x64();
    let mixed_zip_bytes = mk_zip_bytes(&[
        ("AntiLag.pak", &inner_pak),
        ("dll/main.dll", &dll),
        ("js/main.js", b"console.log('antilag');"),
        ("README.md", b"# AntiLag"),
        ("MinHook-LICENSE.txt", b"MIT"),
        ("VERSION", b"0.1.0"),
    ]);
    let antilag_zip = tmp.path().join("AntiLag-0.1.0.zip");
    std::fs::write(&antilag_zip, mixed_zip_bytes).unwrap();

    // Lint check must emit ZERO false non-PAK / non-asset warnings on AntiLag.zip.
    let report = run_lints(
        &BTreeSet::from([
            LintId::ARCHIVE_WITH_ONLY_NON_PAK_FILES,
            LintId::NON_ASSET_FILES,
            LintId::EMPTY_ARCHIVE,
        ]),
        [(
            ModSpecification::new(antilag_zip.to_string_lossy().to_string()),
            antilag_zip.clone(),
        )]
        .into_iter()
        .collect(),
        None,
    )
    .unwrap();
    assert!(report.archive_with_only_non_pak_files_mods.unwrap().is_empty());
    assert!(report.non_asset_file_mods.unwrap().is_empty());
    assert!(report.empty_archive_mods.unwrap().is_empty());

    // Pure UE4SS DLL-only zip must also pass lint without OnlyNonPakFiles.
    let pure_dll_zip = tmp.path().join("PureDll.zip");
    std::fs::write(&pure_dll_zip, mk_zip_bytes(&[("dll/main.dll", &dll)])).unwrap();
    let pure_report = run_lints(
        &BTreeSet::from([LintId::ARCHIVE_WITH_ONLY_NON_PAK_FILES]),
        [(
            ModSpecification::new(pure_dll_zip.to_string_lossy().to_string()),
            pure_dll_zip.clone(),
        )]
        .into_iter()
        .collect(),
        None,
    )
    .unwrap();
    assert!(pure_report.archive_with_only_non_pak_files_mods.unwrap().is_empty());

    // Extract & sync UE4SS for DRG Season 7 (including CJK mod title regression check).
    let plain_cjk_pak = tmp.path().join("DamageRecap.pak");
    std::fs::write(&plain_cjk_pak, &inner_pak).unwrap();
    assert!(
        ue4ss::inspect_mod_for_ue4ss("Damage Recap / 承伤复盘", &plain_cjk_pak)
            .unwrap()
            .is_none()
    );
    let cjk_payload = ue4ss::inspect_mod_for_ue4ss("Damage Recap / 承伤复盘", &antilag_zip)
        .unwrap()
        .expect("CJK-titled mixed zip must yield UE4SS payload");
    assert_eq!(cjk_payload.mod_dir_name, "Damage Recap _ 承伤复盘");

    let payload = ue4ss::inspect_mod_for_ue4ss("AntiLag", &antilag_zip)
        .unwrap()
        .expect("mixed zip must yield UE4SS payload");
    assert!(payload.dll_bytes.is_some());
    assert!(payload.js_files.contains_key("main.js"));

    ue4ss::sync_drg_ue4ss(&bin_dir, true, Some(&ue4ssl_zip), &[payload, cjk_payload]).unwrap();
    assert!(bin_dir.join("dwmapi.dll").is_file());
    assert!(bin_dir.join("ue4ss/UE4SSL.dll").is_file());
    assert!(bin_dir.join("ue4ss/mods/AntiLag/main.dll").is_file());
    assert!(bin_dir.join("ue4ss/mods/AntiLag/js/main.js").is_file());
    assert!(bin_dir
        .join("ue4ss/mods/Damage Recap _ 承伤复盘/main.dll")
        .is_file());
    let ini_text = std::fs::read_to_string(bin_dir.join("ue4ss/UE4SS-settings.ini")).unwrap();
    assert!(ini_text.contains("HookUFunctionBind = 0"));
    assert!(ini_text.contains("CustomUserKey = 42"));
    assert!(root_ini.is_file());

    // Disabling UE4SS / zero active UE4SS mods cleans Mint-managed files without touching root INI.
    ue4ss::sync_drg_ue4ss(&bin_dir, true, Some(&ue4ssl_zip), &[]).unwrap();
    assert!(!bin_dir.join("dwmapi.dll").exists());
    assert!(!bin_dir.join("ue4ss/mods/AntiLag").exists());
    assert!(!bin_dir.join("ue4ss/mods/Damage Recap _ 承伤复盘").exists());
    assert!(root_ini.is_file());

    // Foreign dwmapi.dll guard must refuse to overwrite.
    std::fs::write(bin_dir.join("dwmapi.dll"), b"some-other-tool-dwmapi").unwrap();
    let payload2 = ue4ss::inspect_mod_for_ue4ss("AntiLag", &antilag_zip).unwrap().unwrap();
    let err = ue4ss::sync_drg_ue4ss(&bin_dir, true, Some(&ue4ssl_zip), &[payload2]).unwrap_err();
    assert!(err.to_string().contains("foreign dwmapi.dll"));
    assert_eq!(std::fs::read(bin_dir.join("dwmapi.dll")).unwrap(), b"some-other-tool-dwmapi");
}

#[test]
fn bitfix_lifecycle_foreign_guard_and_wingdk_skip() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let src_lua = tmp.path().join("helper.lua");
    std::fs::write(&src_lua, b"print('hi bitfix')").unwrap();
    let stored = bitfix::import_lua_script(&src_lua, &data_dir).unwrap();
    assert!(stored.is_file());

    let steam_install = DRGInstallation {
        root: tmp.path().join("FSD_Steam"),
        installation_type: DRGInstallationType::Steam,
    };
    std::fs::create_dir_all(steam_install.binaries_directory()).unwrap();

    bitfix::sync_drg_bitfix(
        &steam_install,
        true,
        &[("helper.lua".to_string(), stored.clone())],
    )
    .unwrap();
    assert!(steam_install.binaries_directory().join("d3d9.dll").is_file());
    assert!(steam_install.binaries_directory().join("bitfix/helper.lua").is_file());

    // Disabling Bitfix parks d3d9.dll -> d3d9.dll.disabled and removes managed scripts.
    bitfix::sync_drg_bitfix(&steam_install, false, &[]).unwrap();
    assert!(!steam_install.binaries_directory().join("d3d9.dll").exists());
    assert!(steam_install.binaries_directory().join("d3d9.dll.disabled").is_file());
    assert!(!steam_install.binaries_directory().join("bitfix/helper.lua").exists());

    // Uninstall removes parked dll too.
    bitfix::uninstall_drg_bitfix(&steam_install).unwrap();
    assert!(!steam_install.binaries_directory().join("d3d9.dll.disabled").exists());

    // Foreign d3d9.dll must never be overwritten.
    let foreign_d3d9 = steam_install.binaries_directory().join("d3d9.dll");
    std::fs::write(&foreign_d3d9, b"reshade-d3d9").unwrap();
    let err = bitfix::sync_drg_bitfix(&steam_install, true, &[]).unwrap_err();
    assert!(err.to_string().contains("foreign d3d9.dll"));
    assert_eq!(std::fs::read(&foreign_d3d9).unwrap(), b"reshade-d3d9");

    // WinGDK/Xbox must completely skip Bitfix so Mint's hook d3d9.dll is untouched.
    let xbox_install = DRGInstallation {
        root: tmp.path().join("FSD_Xbox"),
        installation_type: DRGInstallationType::Xbox,
    };
    std::fs::create_dir_all(xbox_install.binaries_directory()).unwrap();
    bitfix::sync_drg_bitfix(&xbox_install, true, &[("helper.lua".to_string(), stored)]).unwrap();
    assert!(!xbox_install.binaries_directory().join("d3d9.dll").exists());
    assert!(!xbox_install.binaries_directory().join("bitfix").exists());
}

#[test]
fn rogue_core_integration_audio_pak_rc_zip_ue4ss_and_uninstall() {
    let tmp = tempfile::tempdir().unwrap();
    let paks_dir = tmp.path().join("RogueCore/Content/Paks");
    let bin_dir = tmp.path().join("RogueCore/Binaries/Win64");
    std::fs::create_dir_all(&paks_dir).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();

    // Synthetic RogueCore-Windows.pak with valid cooked UE 5.6 v21 AssetRegistry.bin.
    let rc_main_pak = paks_dir.join("RogueCore-Windows.pak");
    let cooked_ar = mk_valid_rc_cooked_asset_registry();
    std::fs::write(
        &rc_main_pak,
        mk_pak_bytes(&[("RogueCore/AssetRegistry.bin", &cooked_ar)]),
    )
    .unwrap();
    is_rogue_core_pak(&rc_main_pak).unwrap();
    let install = RcInstallation::from_pak_path(&rc_main_pak).unwrap();
    assert_eq!(install.mod_pak_name(), "RogueCore-Windows_Mods.pak");

    // Mock RC.zip and UE4SSL.zip.
    let rc_zip = tmp.path().join("RC.zip");
    std::fs::write(
        &rc_zip,
        mk_zip_bytes(&[
            ("Paks/_ModManager/BP_SpawnMods.uasset", b"rc-spawn"),
            ("Paks/_IRCMod/BPI_RCMod.uasset", b"rc-bpi"),
            ("__MACOSX/._ignore", b"junk"),
        ]),
    )
    .unwrap();
    let ue4ssl_zip = tmp.path().join("UE4SSL.zip");
    mk_mock_ue4ssl_zip(&ue4ssl_zip, b"rc-dwmapi");

    // Mod 1: standard pak (includes AssetRegistry.bin which must be filtered out).
    let std_pak = tmp.path().join("StandardRc.pak");
    std::fs::write(
        &std_pak,
        mk_pak_bytes(&[
            ("RogueCore/Content/MyMod/Item.uasset", b"item-data"),
            ("RogueCore/AssetRegistry.bin", b"should-skip"),
        ]),
    )
    .unwrap();

    // Mod 2: audio-only pak -> deployed standalone as RogueCore-Windows_audio_<name>_P.pak.
    let audio_pak = tmp.path().join("CoolAudio.pak");
    let audio_files = vec!["RogueCore/Content/Audio/Music.wem".to_string()];
    assert!(is_audio_only_pak(&audio_files));
    std::fs::write(
        &audio_pak,
        mk_pak_bytes(&[("RogueCore/Content/Audio/Music.wem", b"wem-audio")]),
    )
    .unwrap();

    // Mod 3: unpacked Content/ + dll/ + js/ directory.
    let unpacked_dir = tmp.path().join("UnpackedRcMod");
    std::fs::create_dir_all(unpacked_dir.join("Content/Custom")).unwrap();
    std::fs::create_dir_all(unpacked_dir.join("dll")).unwrap();
    std::fs::create_dir_all(unpacked_dir.join("js")).unwrap();
    std::fs::write(unpacked_dir.join("Content/Custom/Skin.uasset"), b"skin").unwrap();
    std::fs::write(unpacked_dir.join("dll/main.dll"), mk_fake_pe_dll_x64()).unwrap();
    std::fs::write(unpacked_dir.join("js/main.js"), b"// rc js mod").unwrap();

    integrate_rogue_core(
        &rc_main_pak,
        vec![
            (mk_mod_info("StandardRc", &std_pak.to_string_lossy()), std_pak),
            (mk_mod_info("CoolAudio", &audio_pak.to_string_lossy()), audio_pak),
            (
                mk_mod_info("UnpackedRcMod", &unpacked_dir.to_string_lossy()),
                unpacked_dir,
            ),
        ],
        RcIntegrateOptions {
            rc_zip_path: rc_zip,
            ue4ss_zip_path: ue4ssl_zip,
            commit_gate: None,
        },
    )
    .unwrap();

    // Check RogueCore-Windows_Mods.pak contents.
    let mod_pak_path = install.mod_pak();
    assert!(mod_pak_path.is_file());
    let mut reader = std::io::BufReader::new(std::fs::File::open(&mod_pak_path).unwrap());
    let pak = repak::PakBuilder::new().reader(&mut reader).unwrap();
    let files: HashSet<String> = pak.files().into_iter().collect();
    assert!(files.contains("RogueCore/Content/MyMod/Item.uasset"));
    assert!(files.contains("RogueCore/Content/Custom/Skin.uasset"));
    assert!(files.contains("RogueCore/Content/_ModManager/BP_SpawnMods.uasset"));
    assert!(files.contains("RogueCore/Content/_IRCMod/BPI_RCMod.uasset"));
    assert!(!files.iter().any(|f| f.to_ascii_lowercase().ends_with("assetregistry.bin")));
    assert!(!files.iter().any(|f| f.contains("__MACOSX")));

    // Check standalone audio pak.
    let expected_audio = paks_dir.join(audio_pak_filename("RogueCore-Windows", "CoolAudio"));
    assert!(expected_audio.is_file());

    // Check UE4SS UE 5.6 config + unpacked DLL/JS deployment.
    assert!(bin_dir.join("dwmapi.dll").is_file());
    assert!(bin_dir.join("ue4ss/mods/UnpackedRcMod/main.dll").is_file());
    assert!(bin_dir.join("ue4ss/mods/UnpackedRcMod/js/main.js").is_file());
    let ini = std::fs::read_to_string(bin_dir.join("ue4ss/UE4SS-settings.ini")).unwrap();
    assert!(ini.contains("MajorVersion = 5"));
    assert!(ini.contains("MinorVersion = 6"));
    assert!(ini.contains("HookProcessInternal = 1"));
    assert!(ini.contains("HookProcessLocalScriptFunction = 1"));

    // Uninstall removes Mods pak, audio pak, and managed UE4SS files.
    uninstall_rogue_core(&rc_main_pak).unwrap();
    assert!(!mod_pak_path.exists());
    assert!(!expected_audio.exists());
    assert!(!bin_dir.join("dwmapi.dll").exists());
}

#[test]
fn groups_member_overrides_and_portable_zip_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let local_mod = tmp.path().join("Bundled.pak");
    std::fs::write(&local_mod, b"bundled-pak-bytes").unwrap();

    let mut mc_shared = ModConfig::new(
        ModSpecification::new(local_mod.to_string_lossy().to_string()),
        false,
    );
    let shared_key = new_id();
    mc_shared.member_id = Some(shared_key.clone());

    let mut ov_a = MemberOverrides::default();
    ov_a.set(&mc_shared, true);
    let mut ov_b = MemberOverrides::default();
    ov_b.set(&mc_shared, false);

    let data = ModData {
        active_profile: "A".to_string(),
        profiles: [
            (
                "A".to_string(),
                ModProfile {
                    mods: vec![ModOrGroup::Group {
                        group_name: "G".to_string(),
                        enabled: true,
                        id: new_id(),
                        member_overrides: ov_a,
                    }],
                    ignored_dependencies: BTreeSet::new(),
                },
            ),
            (
                "B".to_string(),
                ModProfile {
                    mods: vec![ModOrGroup::Group {
                        group_name: "G".to_string(),
                        enabled: true,
                        id: new_id(),
                        member_overrides: ov_b,
                    }],
                    ignored_dependencies: BTreeSet::new(),
                },
            ),
        ]
        .into_iter()
        .collect(),
        groups: [(
            "G".to_string(),
            ModGroup {
                id: new_id(),
                tint_color: Some("Emerald".to_string()),
                mods: vec![mc_shared],
            },
        )]
        .into_iter()
        .collect(),
        bitfix_scripts: Vec::new(),
    };

    assert_eq!(data.ordered_enabled_mods("A").len(), 1);
    assert_eq!(data.ordered_enabled_mods("B").len(), 0);

    // Export profile A as portable ZIP, then import into a fresh ModData & local_mods dir.
    let zip_path = tmp.path().join("profile_a.zip");
    packages::export_profile_to_file(&data, "A", ExportFormat::PortableZip, &zip_path).unwrap();

    let extract_dir = tmp.path().join("fresh_local_mods");
    let mut fresh = ModData::default();
    let imported_name = packages::import_profile_from_file(&mut fresh, &zip_path, &extract_dir).unwrap();
    let enabled = fresh.ordered_enabled_mods(&imported_name);
    assert_eq!(enabled.len(), 1);
    let extracted_path = PathBuf::from(&enabled[0].spec.url);
    assert!(extracted_path.starts_with(&extract_dir));
    assert_eq!(std::fs::read(&extracted_path).unwrap(), b"bundled-pak-bytes");
}

#[test]
fn installation_state_first_launch_and_uninstall_no_false_pending() {
    let make_drg_root = |base: &Path, name: &str| {
        let root = base.join(name).join("FSD");
        let paks = root.join("Content/Paks");
        std::fs::create_dir_all(&paks).unwrap();
        let main_pak = paks.join("FSD-WindowsNoEditor.pak");
        std::fs::write(&main_pak, b"fake-drg-pak").unwrap();
        (main_pak, paks.join("mods_P.pak"))
    };

    // Case 1: Existing mods_P.pak + enabled mods + no installation_state.json -> InSync on first launch.
    let tmp1 = tempfile::tempdir().unwrap();
    let (main_pak1, mods_pak1) = make_drg_root(tmp1.path(), "game1");
    std::fs::write(mods_pak1, b"existing-mods-pak").unwrap();
    let mut state1 = State::init(Dirs::from_path(tmp1.path().join("appdata1")).unwrap()).unwrap();
    state1.config.drg_pak_path = Some(main_pak1);
    state1
        .mod_data
        .profiles
        .get_mut("default")
        .unwrap()
        .mods
        .push(ModOrGroup::Individual(ModConfig::new(
            ModSpecification::new("https://mod.io/g/drg/m/example".to_string()),
            false,
        )));
    state1.mod_data.profiles.get_mut("default").unwrap().mods[0] = match &state1.mod_data.profiles["default"].mods[0] {
        ModOrGroup::Individual(mc) => {
            let mut m = mc.clone();
            m.enabled = true;
            ModOrGroup::Individual(m)
        }
        other => other.clone(),
    };
    assert_eq!(
        installation_state::evaluate_sync_status(&state1, GameMode::Drg),
        InstallSyncStatus::InSync
    );
    // Changing a setting triggers PendingChanges.
    state1.config.enable_modded_tag = true;
    assert!(installation_state::evaluate_sync_status(&state1, GameMode::Drg).is_pending());
    installation_state::save_applied_snapshot(&state1, GameMode::Drg).unwrap();
    assert_eq!(
        installation_state::evaluate_sync_status(&state1, GameMode::Drg),
        InstallSyncStatus::InSync
    );

    // Case 2: Missing mods_P.pak + enabled mods + no installation_state.json -> InSync on first launch.
    let tmp2 = tempfile::tempdir().unwrap();
    let (main_pak2, _mods_pak2) = make_drg_root(tmp2.path(), "game2");
    let mut state2 = State::init(Dirs::from_path(tmp2.path().join("appdata2")).unwrap()).unwrap();
    state2.config.drg_pak_path = Some(main_pak2);
    let mut enabled_mc = ModConfig::new(
        ModSpecification::new("https://mod.io/g/drg/m/one".to_string()),
        false,
    );
    enabled_mc.enabled = true;
    state2
        .mod_data
        .profiles
        .get_mut("default")
        .unwrap()
        .mods
        .push(ModOrGroup::Individual(enabled_mc));
    assert_eq!(
        installation_state::evaluate_sync_status(&state2, GameMode::Drg),
        InstallSyncStatus::InSync
    );
    // Editing mods after initial uninstalled baseline marks PendingChanges.
    let mut enabled_mc2 = ModConfig::new(
        ModSpecification::new("https://mod.io/g/drg/m/two".to_string()),
        false,
    );
    enabled_mc2.enabled = true;
    state2
        .mod_data
        .profiles
        .get_mut("default")
        .unwrap()
        .mods
        .push(ModOrGroup::Individual(enabled_mc2));
    assert!(installation_state::evaluate_sync_status(&state2, GameMode::Drg).is_pending());
    // Saving uninstalled snapshot returns to InSync across reloads until another edit.
    installation_state::save_uninstalled_snapshot(&state2, GameMode::Drg).unwrap();
    assert_eq!(
        installation_state::evaluate_sync_status(&state2, GameMode::Drg),
        InstallSyncStatus::InSync
    );
}

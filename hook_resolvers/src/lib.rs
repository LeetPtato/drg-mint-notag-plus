use patternsleuth::resolvers::futures::future::join_all;
use patternsleuth::resolvers::unreal::blueprint_library::UFunctionBind;
use patternsleuth::resolvers::unreal::fname::{FNameCtorWchar, FNameToString};
use patternsleuth::resolvers::unreal::gmalloc::GMalloc;
use patternsleuth::resolvers::unreal::kismet::{FFrameStep, FFrameStepExplicitProperty};
use patternsleuth::resolvers::unreal::save_game::{
    UGameplayStaticsDoesSaveGameExist, UGameplayStaticsLoadGameFromMemory,
    UGameplayStaticsLoadGameFromSlot, UGameplayStaticsSaveGameToMemory,
    UGameplayStaticsSaveGameToSlot,
};
use patternsleuth::resolvers::unreal::*;
use patternsleuth::resolvers::*;
use patternsleuth::scanner::Pattern;
#[derive(Debug, PartialEq)]
#[cfg_attr(
    feature = "serde-resolvers",
    derive(serde::Serialize, serde::Deserialize)
)]
pub struct GetServerName(pub usize);
impl_resolver_singleton!(collect, GetServerName);
impl_resolver_singleton!(PEImage, GetServerName, |ctx| async {
    let patterns = [
        "48 89 5C 24 10 48 89 6C 24 18 48 89 74 24 20 57 41 56 41 57 48 83 EC 30 45 33 FF 4C 8B F2 48 8B D9 44 89 7C 24 50 41 8B FF"
    ];

    let res = join_all(patterns.iter().map(|p| ctx.scan(Pattern::new(p).unwrap()))).await;

    // matches two but the first is the one we need
    // could potentially get number of xrefs if this becomes problematic
    Ok(Self(
        res.into_iter()
            .flatten()
            .next()
            .context("expected at least one")?,
    ))
});

#[derive(Debug, PartialEq)]
#[cfg_attr(
    feature = "serde-resolvers",
    derive(serde::Serialize, serde::Deserialize)
)]
pub struct Disable(pub usize);
impl_resolver_singleton!(collect, Disable);
impl_resolver_singleton!(PEImage, Disable, |ctx| async {
    let patterns = [
        "4C 8B B4 24 48 01 00 00 0F 84",
        "4C 8B B4 24 D8 01 00 00 0F 84",
    ];

    let res = join_all(patterns.iter().map(|p| ctx.scan(Pattern::new(p).unwrap()))).await;

    Ok(Self(ensure_one(res.into_iter().flatten())?))
});

#[derive(Debug, PartialEq)]
#[cfg_attr(
    feature = "serde-resolvers",
    derive(serde::Serialize, serde::Deserialize)
)]
pub struct FOnlineSessionSettingsSetFString(pub usize);
impl_resolver_singleton!(collect, FOnlineSessionSettingsSetFString);
impl_resolver_singleton!(PEImage, FOnlineSessionSettingsSetFString, |ctx| async {
    let patterns = ["48 89 5C 24 ?? 48 89 54 24 ?? 55 56 57 48 83 EC 40 49 8B F8 48 8D 69"];
    let res = join_all(patterns.iter().map(|p| ctx.scan(Pattern::new(p).unwrap()))).await;
    Ok(Self(ensure_one(res.into_iter().flatten())?))
});

#[derive(Debug, PartialEq)]
#[cfg_attr(
    feature = "serde-resolvers",
    derive(serde::Serialize, serde::Deserialize)
)]
pub struct USessionHandlingFSDFillSessionSetttingInner(pub usize);
impl_resolver_singleton!(collect, USessionHandlingFSDFillSessionSetttingInner);
impl_resolver_singleton!(
    PEImage,
    USessionHandlingFSDFillSessionSetttingInner,
    |ctx| async {
        let patterns = [
            "48 89 5C 24 ?? 48 89 4C 24 ?? 55 56 57 41 54 41 55 41 56 41 57 48 8B EC 48 81 EC 80 00 00 00 4C 8B FA",
            "48 89 5C 24 ?? 4C 89 4C 24 ?? 48 89 4C 24 ?? 55 56 57 41 54 41 55 41 56 41 57 48 8B EC 48 83 EC 70",
        ];
        let res = join_all(patterns.iter().map(|p| ctx.scan(Pattern::new(p).unwrap()))).await;
        Ok(Self(ensure_one(res.into_iter().flatten())?))
    }
);

#[derive(Debug, PartialEq)]
#[cfg_attr(
    feature = "serde-resolvers",
    derive(serde::Serialize, serde::Deserialize)
)]
pub struct FMemoryFree(pub usize);
impl_resolver_singleton!(collect, FMemoryFree);
impl_resolver_singleton!(PEImage, FMemoryFree, |ctx| async {
    let patterns = ["48 85 C9 74 ?? 53 48 83 EC 20 48 8B D9 48 8B 0D"];

    let res = join_all(patterns.iter().map(|p| ctx.scan(Pattern::new(p).unwrap()))).await;

    Ok(Self(ensure_one(res.into_iter().flatten())?))
});

impl_try_collector! {
    #[derive(Debug, PartialEq)]
        #[cfg_attr(
        feature = "serde-resolvers",
        derive(serde::Serialize, serde::Deserialize)
    )]
    pub struct ServerModsResolution {
        pub set_fstring: FOnlineSessionSettingsSetFString,
        pub fill_session_setting: USessionHandlingFSDFillSessionSetttingInner,
    }
}

impl_try_collector! {
    #[derive(Debug, PartialEq)]
        #[cfg_attr(
        feature = "serde-resolvers",
        derive(serde::Serialize, serde::Deserialize)
    )]
    pub struct ServerNameResolution {
        pub get_server_name: GetServerName,
    }
}

impl_try_collector! {
    #[derive(Debug, PartialEq)]
    #[cfg_attr(feature = "serde-resolvers", derive(serde::Serialize, serde::Deserialize))]
    pub struct SaveGameResolution {
        pub fmemory_free: FMemoryFree,
        pub save_game_to_memory: UGameplayStaticsSaveGameToMemory,
        pub save_game_to_slot: UGameplayStaticsSaveGameToSlot,
        pub load_game_from_memory: UGameplayStaticsLoadGameFromMemory,
        pub load_game_from_slot: UGameplayStaticsLoadGameFromSlot,
        pub does_save_game_exist: UGameplayStaticsDoesSaveGameExist,
    }
}

impl_try_collector! {
    #[derive(Debug, PartialEq)]
        #[cfg_attr(
        feature = "serde-resolvers",
        derive(serde::Serialize, serde::Deserialize)
    )]
    pub struct CoreResolution {
        pub gmalloc: GMalloc,
        pub fnametostring: FNameToString,
        pub fname_ctor_wchar: FNameCtorWchar,
        pub uobject_base_utility_get_path_name: UObjectBaseUtilityGetPathName,
        pub ufunction_bind: UFunctionBind,
        pub fframe_step: FFrameStep,
        pub fframe_step_explicit_property: FFrameStepExplicitProperty,
    }
}

impl_collector! {
    #[derive(Debug, PartialEq)]
    #[cfg_attr(feature = "serde-resolvers", derive(serde::Serialize, serde::Deserialize))]
    pub struct HookResolution {
        pub fmemory_free: FMemoryFree,
        pub disable: Disable,
        pub core: CoreResolution,
        pub server_mods: ServerModsResolution,
        pub server_name: ServerNameResolution,
        pub save_game: SaveGameResolution,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires local Deep Rock Galactic Steam installation"]
    fn resolve_local_fsd_shipping_exe() {
        let exe_path = std::path::Path::new(
            r"C:\Program Files (x86)\Steam\steamapps\common\Deep Rock Galactic\FSD\Binaries\Win64\FSD-Win64-Shipping.exe",
        );
        let data = std::fs::read(exe_path).expect("failed to read FSD-Win64-Shipping.exe");
        let image =
            patternsleuth::image::Image::read::<&std::path::Path>(None, &data, None, false)
                .expect("failed to parse PE image");
        let res = image
            .resolve(HookResolution::resolver())
            .expect("resolver scan failed");
        println!("{:#x?}", res);
        assert!(res.fmemory_free.is_ok(), "fmemory_free failed: {:?}", res.fmemory_free);
        assert!(res.disable.is_ok(), "disable failed: {:?}", res.disable);
        assert!(res.core.is_ok(), "core failed: {:?}", res.core);
        assert!(res.server_mods.is_ok(), "server_mods failed: {:?}", res.server_mods);
        assert!(res.server_name.is_ok(), "server_name failed: {:?}", res.server_name);
        assert!(res.save_game.is_ok(), "save_game failed: {:?}", res.save_game);
    }
}

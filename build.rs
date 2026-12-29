fn main() {
    if std::env::var("CARGO_CFG_TARGET_ARCH").ok().as_deref() == Some("wasm32") {
        return;
    }
    let root = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let gme = root.join("vendor/game-music-emu/gme");
    println!("cargo:rerun-if-changed={}", gme.display());

    let sources = [
        "Ay_Apu.cpp", "Ay_Cpu.cpp", "Ay_Emu.cpp", "Blip_Buffer.cpp", "Classic_Emu.cpp",
        "Data_Reader.cpp", "Dual_Resampler.cpp", "Effects_Buffer.cpp", "Fir_Resampler.cpp",
        "Gb_Apu.cpp", "Gb_Cpu.cpp", "Gb_Oscs.cpp", "Gbs_Emu.cpp", "Gme_File.cpp", "Gym_Emu.cpp",
        "Hes_Apu.cpp", "Hes_Cpu.cpp", "Hes_Emu.cpp", "Kss_Cpu.cpp", "Kss_Emu.cpp", "Kss_Scc_Apu.cpp",
        "M3u_Playlist.cpp", "Multi_Buffer.cpp", "Music_Emu.cpp", "Nes_Apu.cpp", "Nes_Cpu.cpp",
        "Nes_Fme7_Apu.cpp", "Nes_Namco_Apu.cpp", "Nes_Oscs.cpp", "Nes_Vrc6_Apu.cpp", "Nsf_Emu.cpp",
        "Nsfe_Emu.cpp", "Sap_Apu.cpp", "Sap_Cpu.cpp", "Sap_Emu.cpp", "Sms_Apu.cpp", "Snes_Spc.cpp",
        "Spc_Cpu.cpp", "Spc_Dsp.cpp", "Spc_Emu.cpp", "Spc_Filter.cpp", "Vgm_Emu.cpp",
        "Vgm_Emu_Impl.cpp", "Ym2413_Emu.cpp", "Ym2612_GENS.cpp", "gme.cpp",
    ];

    let mut build = cc::Build::new();
    build
        .cpp(true)
        .include(&gme)
        .define("VGM_YM2612_GENS", None)
        .define("NDEBUG", None)
        .define("BLARGG_BUILD_DLL", None)
        .flag_if_supported("-Wno-unused-parameter")
        .flag_if_supported("-Wno-sign-compare");
    for source in sources {
        build.file(gme.join(source));
    }
    build.compile("gme");
}

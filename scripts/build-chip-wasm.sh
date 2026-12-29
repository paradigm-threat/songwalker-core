#!/usr/bin/env bash
# Build the browser chip renderer from the vendored Game Music Emu sources.
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
gme="$here/vendor/game-music-emu/gme"
out_dir="${1:-$here/../songwalker-js/src/wasm}"
zig="${ZIG:-$(command -v zig || true)}"
if [[ ! -x "$zig" ]]; then
  echo "zig not found at $zig" >&2
  exit 1
fi
build_dir=$(mktemp -d "$here/.chip-wasm.XXXXXX")
trap 'rm -rf "$build_dir"' EXIT
mkdir -p "$out_dir"
sources=(
  Ay_Apu.cpp Ay_Cpu.cpp Ay_Emu.cpp Blip_Buffer.cpp Classic_Emu.cpp Data_Reader.cpp
  Dual_Resampler.cpp Effects_Buffer.cpp Fir_Resampler.cpp Gb_Apu.cpp Gb_Cpu.cpp Gb_Oscs.cpp
  Gbs_Emu.cpp Gme_File.cpp Gym_Emu.cpp Hes_Apu.cpp Hes_Cpu.cpp Hes_Emu.cpp Kss_Cpu.cpp
  Kss_Emu.cpp Kss_Scc_Apu.cpp M3u_Playlist.cpp Multi_Buffer.cpp Music_Emu.cpp Nes_Apu.cpp
  Nes_Cpu.cpp Nes_Fme7_Apu.cpp Nes_Namco_Apu.cpp Nes_Oscs.cpp Nes_Vrc6_Apu.cpp Nsf_Emu.cpp
  Nsfe_Emu.cpp Sap_Apu.cpp Sap_Cpu.cpp Sap_Emu.cpp Sms_Apu.cpp Snes_Spc.cpp Spc_Cpu.cpp
  Spc_Dsp.cpp Spc_Emu.cpp Spc_Filter.cpp Vgm_Emu.cpp Vgm_Emu_Impl.cpp Ym2413_Emu.cpp
  Ym2612_GENS.cpp gme.cpp
)
objs=()
for source in "${sources[@]}"; do
  obj="${build_dir}/${source%.cpp}.o"
  "$zig" c++ -target wasm32-wasi -O2 -fno-exceptions -fno-rtti -DNDEBUG -DBLARGG_BUILD_DLL -DVGM_YM2612_GENS \
    -I "$gme" -c "$gme/$source" -o "$obj"
  objs+=("$obj")
done
"$zig" c++ -target wasm32-wasi -O2 -fno-exceptions -fno-rtti -DNDEBUG -I "$gme" \
  -c "$here/wasm/chip_decode.cpp" -o ${build_dir}/chip_decode.o
"$zig" c++ -target wasm32-wasi -O2 -fno-exceptions -fno-rtti \
  -c "$here/wasm/cxx_wasm_rt.cpp" -o ${build_dir}/cxx_wasm_rt.o
"$zig" c++ -target wasm32-wasi -O2 -fno-exceptions -nostdlib++ -mexec-model=reactor \
  -Wl,--export=chip_alloc -Wl,--export=chip_dealloc -Wl,--export=chip_set_sample_rate \
  -Wl,--export=chip_sample_rate -Wl,--export=chip_voice_names -Wl,--export=chip_render \
  -Wl,--export=chip_render_metered -Wl,--export=chip_voice_peak_ptr -Wl,--export=chip_voice_peak_count \
  -Wl,--export=chip_pcm_ptr -Wl,--export=chip_pcm_frames \
  -o "$out_dir/songwalker_chip.wasm" "${objs[@]}" ${build_dir}/chip_decode.o ${build_dir}/cxx_wasm_rt.o
cp "$here/vendor/game-music-emu/NOTICE" "$out_dir/GME_NOTICE.txt"
echo "wrote $out_dir/songwalker_chip.wasm"

#!/usr/bin/env bash
# A linux-belobug ág (Belobug + avatarmanz "renderer port" vonal) indítója Linuxra (umu-run + Proton).
# A fork nem ismeri a victory-play.exe-t: "victory.exe run <exe> --execute" indul, a beállítások
# környezeti változókból jönnek (mint a fork scripts/play.ps1-ében). A napló (stderr) egy .bat-on
# át kerül a logs/run-<idő>.log fájlba, mert umu alatt a Windows-os stderr nem jön vissza.
#
# Használat: port-linux.sh [preset]
#   fsr4k   RT + FSR 4 Quality 1440p→4K, a fork alapbeállításaival (alap)
#   Minden presetben alap: VICTORY_PORT_CONSTANTS=1 + VICTORY_WIDE_THREADS=5 (lásd lent). A port 1 Wine
#   alatt csak a linux-belobug2 c6af342f+ buildekkel jó (p2 és újabb); régebbi VICTORY_EXE-vel (c2, c1, ...)
#   adj VICTORY_PORT_CONSTANTS=0-t, különben fekete kép.
#   ports   ugyanez az összes renderer-patchcsel (VICTORY_PORT_CONSTANTS/DESCRIPTORS/CBV/GUARD/JOURNAL=1) — Linuxon mérve sokkal lassabb (421 vs 178 ms)
#   safe    RT + FSR 4, a fork "-Safe" módja (az újabb gyorsítások nélkül)
#   noRT    FSR 4, ray tracing nélkül
# Környezet: minden VICTORY_* átmegy (a preset csak az üres értékeket tölti ki).
# Teljes képernyő gamescope-pal: VICTORY_GAMESCOPE=1 ./port-linux.sh (részletek lent, a gamescope-blokknál).
# AMD frame generation (FSR 3 képköztes képkocka, opcionális): VICTORY_FRAMEGEN=1 ./port-linux.sh. Kell hozzá a
#   fidelityfx/amd_fidelityfx_framegeneration_dx12.dll (AMD FidelityFX SDK v2.4.0, lásd fidelityfx/SOURCE.txt). A játék
#   FSR-bemeneteiből (mélység, mozgásvektorok) minden két képkocka közé egy generált kerül; ~30 fps alapnál az AMD
#   60+ fps alapot ajánl, ezért több lehet a hiba a képen és +1 képkocka a késleltetés. Az UI is mozdulhat vele.
#   VICTORY_FRAMEGEN_DIRECT=1: ugyanez az AMD proxy swap chain-je NÉLKÜL (lobomfz-féle). A proxy saját sora miatt a
#   vkd3d-proton RADV-n darabolta a mi sorunkat (alap 34 -> 42 ms); így a generált képkocka a present listájában készül
#   és azonnal megjelenik, a valódi fél képkockával később. VKD3D_SWAPCHAIN_LATENCY_FRAMES=6 (két present/frame).
# lsfg-vk frame generation (Lossless Scaling, Vulkan-réteg; kell a Lossless.dll): VICTORY_LSFG=2 ./port-linux.sh.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=/dev/null
source "$HERE/linux.conf"
to_win() { printf 'Z:%s' "${1//\//\\}"; }

preset=${1:-fsr4k}
set_default() { [[ -n ${!1:-} ]] || export "$1=$2"; }
# A fork scripts/play.ps1 alapbeállításai.
base() {
    for kv in VICTORY_TEXTURE_NO_WAIT=1 VICTORY_RELAY=2 VICTORY_WIDE_BACK=1 VICTORY_CARD_REHASH_RUNS=1 \
        VICTORY_JOIN_COPIES=1 VICTORY_INDIRECT_WINDOW=1 VICTORY_RELAY_COPY=1 VICTORY_CARD_STEPS=2 \
        VICTORY_INDIRECT_BATCH=2 VICTORY_MAP_THREADS=1 VICTORY_TITLE_PRIORITIES=0 VICTORY_CARD_AWAKE=1 \
        VICTORY_SHOW_AFTER=1 VICTORY_AMBIENT=0.8 VICTORY_FSR_4K=quality; do
        set_default "${kv%%=*}" "${kv#*=}"
    done
}
fast() { set_default VICTORY_THIN 1; set_default VICTORY_JOIN_PARTS 8; set_default VICTORY_UPLOAD_AHEAD 1; }
rt() { set_default VICTORY_BVH_BUILDER 1; set_default VICTORY_AMBIENT_RT 0.7,1.5; }
case $preset in
    fsr4k) base; fast; rt ;;
    ports) base; fast; rt
        for p in CONSTANTS DESCRIPTORS CBV GUARD JOURNAL; do set_default "VICTORY_PORT_$p" 1; done ;;
    safe) base; rt; set_default VICTORY_UNDER_WIDE 0; set_default VICTORY_LAND_ECHO 0 ;;
    noRT) base; fast ;;
    -h | --help | help) awk 'NR > 1 && /^#/ { print; next } NR > 1 { exit }' "$0"; exit 0 ;;
    *) echo "Ismeretlen preset: $preset (port-linux.sh --help)" >&2; exit 2 ;;
esac

# Teljes képernyő gamescope-pal (VICTORY_GAMESCOPE=1): a játék egy beágyazott gamescope-ban fut, amely a
# monitoron teljes képernyős (-f), a játék ablaka pedig kitölti a gamescope képernyőjét (VICTORY_FULLSCREEN=1).
#   VICTORY_GAMESCOPE_SIZE=3840x2160   a gamescope belső képernyője (a játék ennyit lát; a monitorra skáláz)
#   VICTORY_GAMESCOPE_ARGS="..."       további gamescope-kapcsolók, pl. "--adaptive-sync" vagy "-W 2560 -H 1440"
#   VICTORY_GAMESCOPE_HDR=itm          HDR-kijelzőn: a gamescope az SDR-képből becsült HDR-t ad (inverz
#                                      tónusleképezés). Valódi HDR nincs: a játéknak SDR-kimenetet jelentünk.
# Valódi HDR10 (2026-12-03): VICTORY_HDR=1 VICTORY_GAMESCOPE=1 ./port-linux.sh fsr4k. A játéknak HDR-t jelentünk
#   (csak induláskor dől el), a gamescope --hdr-enabled-del fut, a swap chain PQ/BT.2020. A kijelző csúcsfényereje
#   a játéknak: VICTORY_HDR_NITS (alap 1000), egész képre VICTORY_HDR_FULL_NITS (alap ugyanaz), legkisebb
#   VICTORY_HDR_MIN_NITS (alap 0). A naplóban: "HDR mode: enabled", "HDR: the swap chain presents in HDR".
if [[ ${VICTORY_GAMESCOPE:-0} == 1 && -z ${VICTORY_IN_GAMESCOPE:-} ]]; then
    command -v gamescope >/dev/null || { echo "VICTORY_GAMESCOPE=1, de nincs gamescope a PATH-on" >&2; exit 1; }
    gs_size=${VICTORY_GAMESCOPE_SIZE:-3840x2160}
    gs=(gamescope -f -w "${gs_size%x*}" -h "${gs_size#*x}")
    [[ ${VICTORY_GAMESCOPE_HDR:-0} == itm && ${VICTORY_HDR:-0} != 1 ]] && gs+=(--hdr-enabled --hdr-itm-enabled)
    [[ ${VICTORY_HDR:-0} == 1 ]] && gs+=(--hdr-enabled)
    read -r -a gs_extra <<<"${VICTORY_GAMESCOPE_ARGS:-}"
    export VICTORY_IN_GAMESCOPE=1 VICTORY_FULLSCREEN="${VICTORY_FULLSCREEN-1}"
    exec "${gs[@]}" "${gs_extra[@]}" -- "$HERE/$(basename "${BASH_SOURCE[0]}")" "$preset"
fi

export WINEPREFIX="$WINEPREFIX_DIR" GAMEID=0 PROTONFIXES_DISABLE=1
# HDR10 (VICTORY_HDR=1): a Proton/DXVK-dxgi HDR-kimenete és a gamescope WSI-rétegének HDR-je.
if [[ ${VICTORY_HDR:-0} == 1 ]]; then
    export DXVK_HDR=1 PROTON_ENABLE_HDR=1 ENABLE_HDR_WSI=1
    [[ -z ${VICTORY_IN_GAMESCOPE:-} ]] && echo "VICTORY_HDR=1 gamescope nélkül: csak HDR-képes Wayland-meghajtóval megy (VICTORY_GAMESCOPE=1 ajánlott)" >&2
fi
export PROTONPATH="${PROTONPATH:-$PROTONPATH_RUN}"
# FSR 4: a Proton amdxc64.dll shimje ezzel tölti be az AMD driver-providert (4.1.1) a prefixből.
export FSR4_UPGRADE="${FSR4_UPGRADE:-1}"
export MESA_SHADER_CACHE_MAX_SIZE="${MESA_SHADER_CACHE_MAX_SIZE:-16G}"
# A játék GPU-watchdogja 30 s frame nélkül leállítja a futást; 600 s (csak az ismert retail buildben).
export VICTORY_WATCHDOG_S="${VICTORY_WATCHDOG_S-600}"
# Proton: native Linux system calls from code at 0x7001_0000_0000+ (the runtime's VICTORY_LINUX_* ways).
export WINE_HACK_NATIVE_SYSCALLS="${WINE_HACK_NATIVE_SYSCALLS-1}"
# A runtime Linux-natív útjai (mérve 2026-11-27: 207 -> 82 ms/frame medián): natív syscall + PAGEMAP_SCAN.
export VICTORY_LINUX_SYSCALLS="${VICTORY_LINUX_SYSCALLS-1}" VICTORY_LINUX_SCAN="${VICTORY_LINUX_SCAN-1}"
# Linux-mérés 2026-11-27 (linux-belobug2 + c6af342f/d023afd2, idő alapú ab2.sh): a port 1 Wine alatt
# helyben tartja a 185 MB-os konstans-heapet (a kép ugyanaz), az 5 wide-szál a frissítéseket osztja szét;
# a c2 buildhez képest 150 -> 120 ms/frame, betöltés 80-107 -> 43 s. Kikapcsolás: =0 / =2.
export VICTORY_PORT_CONSTANTS="${VICTORY_PORT_CONSTANTS-1}" VICTORY_WIDE_THREADS="${VICTORY_WIDE_THREADS-5}"
# 2026-11-28: a 32 bites grafikus memória (185 MB) maga a kártya heapje a rendszermemóriában (GTT), a játék
# címére leképezve: nincs userptr, a kernel nem járja be beküldésenként (vkd3d_queue sys 26 -> 2 %);
# ab2 4 pár: 119 -> 110 ms/frame, a kép rendben. Kikapcsolás: VICTORY_LINUX_GTT_HOME=0.
export VICTORY_LINUX_GTT_HOME="${VICTORY_LINUX_GTT_HOME-1}"
# 2026-11-28: a teljes fizikai lappool (6,5 GB) a kártya heapjeiből áll, a 4 GiB fölötti pufferek is helyben
# (ab2 8 pár: 104,5 -> 95,5 ms/frame medián, 6/8 pár jobb, a kép rendben). A pool a GPU memóriakeretébe
# számít: csak akkor kapcsol be, ha az legalább 20 GB (kernelparaméter: amdgpu.gttsize=24576
# ttm.pages_limit=6291456), különben a beküldések memóriahiánnyal elbuknak. Kikapcsolás: =0.
gtt_mb=0
for f in /sys/class/drm/card*/device/mem_info_gtt_total; do
    [[ -r $f ]] && (( $(cat "$f") >> 20 > gtt_mb )) && gtt_mb=$(( $(cat "$f") >> 20 ))
done
if (( gtt_mb >= 20000 )); then
    export VICTORY_LINUX_GTT_POOL="${VICTORY_LINUX_GTT_POOL-1}" VICTORY_PORT_BUFFERS="${VICTORY_PORT_BUFFERS-1}"
    # 2026-11-29: a játék privát GPU-memóriája is a kártya heapje, és a konstanspufferek ott olvasódnak, ahol
    # a játék írta őket (renderer port 5: a shaderek nyers bájtként olvassák, 16 bájtos igazítással). A három
    # kis konstanspuffer, amelyre a beküldő szál frame-enként 13-18 ms-ot várt (a játék az elküldés után ír
    # beléjük, mint konzolon szabad), így helyben van: a kártya sorrendben, futáskor olvassa, nincs várakozás
    # és nincs másolás (VICTORY_PREDICT_STATS mérése). ab2 3 pár: 46 -> 43 ms/frame, a kép tiszta. Az első
    # futás a shadereket újrafordítja (a kapcsoló a shader-gyorsítótár kulcsában van). Kikapcsolás: =0.
    export VICTORY_LINUX_GTT_PRIVATE="${VICTORY_LINUX_GTT_PRIVATE-1}" VICTORY_PORT_CBV="${VICTORY_PORT_CBV-1}"
elif [[ ${VICTORY_LINUX_GTT_POOL:-0} == 1 ]]; then
    echo "Figyelem: VICTORY_LINUX_GTT_POOL=1, de a GPU memóriakerete csak $gtt_mb MB (legalább 20000 kell)." >&2
fi
# Egységes memória Linuxon (2026-11-27): a libdrm minden userptr-importot AMDGPU_GEM_USERPTR_ANONONLY-val
# kér, ezért a kernel a Wine memfd-szekcióit (a title fizikai lapjait) elutasítja, és a vkd3d csendben saját
# memóriát ad a heapnek. A shim (scripts/linux/userptr-shim) ezt az egy jelzőt törli: a kártya a szekció
# lapjait látja, minden aliasukkal együtt. VICTORY_LINUX_USERPTR_SHIM=1: be (kísérleti, alapból ki).
if [[ ${VICTORY_LINUX_USERPTR_SHIM:-0} == 1 && -f $HERE/libvictory_userptr_shim.so ]]; then
    export LD_PRELOAD="$HERE/libvictory_userptr_shim.so${LD_PRELOAD:+:$LD_PRELOAD}" VICTORY_USERPTR_SHIM_LOG=${VICTORY_USERPTR_SHIM_LOG:-1}
    # A umu gamescope-munkamenetben (XDG_*_DESKTOP=gamescope, a beágyazott gamescope is beállítja) üresre
    # állítja az LD_PRELOAD-ot (umu_run.py, "FIXME"); a headless bench-nek nem kell a munkamenet-jelzés.
    [[ ${XDG_CURRENT_DESKTOP:-} == gamescope ]] && export XDG_CURRENT_DESKTOP=""
    [[ ${XDG_SESSION_DESKTOP:-} == gamescope ]] && export XDG_SESSION_DESKTOP=""
fi
# 2026-11-28: hardveres RT a játék sugárbejáróinak (az RDNA kártya BVH-csomópont-tesztje): saját vkd3d-proton
# (DexNomRuntime/hwbvh/) és saját Mesa (../mesa-victory), mindkettő a játék mellett, a rendszeré érintetlen
# (építés: VIctory/scripts/linux/hwbvh/build.sh). ab2 3 pár: 95 -> 58 ms/frame, a kép tiszta.
# Ha mind megvan, alapból ez indul; kikapcsolás: VICTORY_HW_BVH=0.
mesa_icd="$(dirname "$HERE")/mesa-victory/share/vulkan/icd.d/radeon_icd.x86_64.json"
# (Csak olyan VICTORY_EXE-vel, amely mellett ott a saját d3d12core.dll (hwbvh*/): a gyári vkd3d-proton nem
# ismeri az utasítást.)
if [[ ${VICTORY_HW_BVH-1} == 1 && -f $HERE/hwbvh/d3d12core.dll && -f $HERE/hwbvh/victory.exe && -f $mesa_icd ]] \
    && [[ -z ${VICTORY_EXE:-} || -f "$(dirname "${VICTORY_EXE}")/d3d12core.dll" ]]; then
    export VICTORY_HW_BVH=1 VICTORY_HW_BVH_WINE=1 VK_DRIVER_FILES="${VK_DRIVER_FILES:-$mesa_icd}"
    export VICTORY_EXE="${VICTORY_EXE:-$HERE/hwbvh/victory.exe}"
fi
# 2026-11-29 (az RDNA4-fork, fcompanies/victory-linux-rdna4 mérése nyomán): a write-combined memóriába írt
# shader-eredmények nem íródnak vissza (a konzol CPU-ja nem olvassa őket); 1 MB alatt igen. Visszaírás
# 59 -> 4,5 MB/frame, ab2 3 pár hardveres RT-vel: 56 -> 50 ms/frame, a kép tiszta. Kikapcsolás: =0.
# (Az RDNA4-fork VICTORY_TEXTURE_ROOM_PERCENT=80 és VICTORY_CARD_BUFFERS_MIN_KB=64 beállítása magában 47 -> 46
# ms/frame volt, a port 5 mellett már semleges (ab2 3 pár: 45 / 46), ezért nincs alapból bekapcsolva.)
# 2026-11-30: a port 1 helyben olvasott indirekt rajzolásainak ellenőrzése kötegben, a játék barrierjei között
# (a konzol szabálya: a GPU által írt paramétert a játék csak barrier után olvashatja), nem egyenként két teljes
# GPU-várakozással: 3600 ellenőrzés helyett ~185 köteg frame-enként. ab2 3 pár: 51 -> 39 ms/frame, a kép tiszta
# (pálmák, utca, karakterek rendben). Kikapcsolás: VICTORY_PORT_CONSTANTS_ORDER_BATCH= (üres) vagy 0.
export VICTORY_PORT_CONSTANTS_ORDER_BATCH="${VICTORY_PORT_CONSTANTS_ORDER_BATCH-sync}"
export VICTORY_WC_NO_BACK="${VICTORY_WC_NO_BACK-1}" VICTORY_WC_NO_BACK_MIN_KB="${VICTORY_WC_NO_BACK_MIN_KB-1024}"
# 2026-11-29 (az RDNA4-fork alapbeállításai): 2 GB pufferen kívüli ablak a kártya CPU-ról írható memóriájában
# (GPU_UPLOAD heap, nincs másolat és változáslista), és 4 listafordító szál. ab2 3 pár hardveres RT-vel:
# 49 -> 46 ms/frame (48/51/49 -> 42/46/48), a kép tiszta. Kikapcsolás: VICTORY_WINDOWS_BAR_MB=0.
export VICTORY_WINDOWS_BAR_MB="${VICTORY_WINDOWS_BAR_MB-2048}" VICTORY_THIN_THREADS="${VICTORY_THIN_THREADS-8}"
# 2026-12-03 (SMT bekapcsolva, 16 logikai mag): 8 listafordító szál, és az új kártyamemória nem vár egy saját
# másolási sor körbefordulására (VICTORY_WAIT_RESIDENT=0). vkd3d-proton alatt a MakeResident üres, a Vulkan-memória
# lefoglaláskor már használható; a várakozás játékmenet közben ~195 ms/s volt (főleg "shared buffer", listaszálakon,
# kameraváltáskor csúcsosan). abn 1-1 futás, 120 s az első A-nyomás után: 4 szál + várakozás 37 ms/frame, 16% ablak
# 40 ms felett -> 4 szál, nincs várakozás 34 ms, 11% -> 8 szál, nincs várakozás 34 ms, 5%. Vissza: =4 / =1.
export VICTORY_WAIT_RESIDENT="${VICTORY_WAIT_RESIDENT-0}"
# 2026-12-03 (VIctory-Darner #311 nyomán): a listák nézetei frame-enként megtartva (VICTORY_LIST_VIEWS_FRAME),
# egy tábla descriptor-másolásai egy hívásban (VICTORY_VIEW_BATCH), a lista saját dinamikus slotjaiba közvetlenül
# (VICTORY_DIRECT_DYNAMIC). abn 2 kör, A után 120 s (meresek/2026-12-03-darner311-direkt-fg): alap 35 ms, 16,2%
# 40 ms felett, legrosszabb 5% 68,7 ms -> mindhárom 35 ms, 10,5%, 58,0 ms. Kikapcsolás: =0.
export VICTORY_LIST_VIEWS_FRAME="${VICTORY_LIST_VIEWS_FRAME-1}" VICTORY_VIEW_BATCH="${VICTORY_VIEW_BATCH-1}"
export VICTORY_DIRECT_DYNAMIC="${VICTORY_DIRECT_DYNAMIC-1}"
# 2026-12-03: "szappanbőr" javítása. A textúra feltöltése nem marad ki akkor sem, ha a kártyán lévő másolat
# "ugyanazokat a byte-okat tartalmazza" (VICTORY_TEXTURE_SAME): ez a jelzés néha téves volt, és a karakterek bőre a kis
# felbontású (vagy idegen) tartalommal maradt. Fotós teszt (meresek/2026-12-03-szappan-fotok): alap két futásban
# szappanos kéz, TEXTURE_SAME=0-val részletes; abn 2 kör: 35 -> 34 ms, 18% -> 11% 40 ms felett. Vissza: =1.
export VICTORY_TEXTURE_SAME="${VICTORY_TEXTURE_SAME-0}"
# 2026-11-29 (MJ26-fork, a VIctory-NVIDIA 1788f11 nyomán): a BVH-építő tömörített méreteinek kis másolatai a
# lista lefutása után (beküldéskor egy régebbi struktúra méretét olvasták, és a tömörítés túlírt). Csak a
# BVH-építővel (rt preset). ab2 3 pár: 48 -> 46 ms/frame. Kikapcsolás: =0.
export VICTORY_BVH_SIZE_COPY="${VICTORY_BVH_SIZE_COPY-1}"
# Útvonalak (a fork victory.toml helyett): a régi ág adataitól külön.
mkdir -p "$HERE/cache-port" "$HERE/data-port" "$HERE/logs"
export VICTORY_GAME_DIR="${VICTORY_GAME_DIR:-$(to_win "$(dirname "$GAME_EXE_SAVED")")}"
export VICTORY_CACHE_DIR="${VICTORY_CACHE_DIR:-$(to_win "$HERE/cache-port")}"
export VICTORY_DATA_DIR="${VICTORY_DATA_DIR:-$(to_win "$HERE/data-port")}"
export VICTORY_FIDELITYFX_DIR="${VICTORY_FIDELITYFX_DIR:-$(to_win "$HERE/fidelityfx")}"
export VICTORY_LOG="${VICTORY_LOG:-info}"
# lsfg-vk (Lossless Scaling frame generation Vulkan-rétegként, a vkd3d-proton ALATT: nem nyúl a D3D12 sorunkhoz,
# a végső képből interpolál, HUD-dal együtt): VICTORY_LSFG=2 (szorzó: 2, 3, 4). Kell hozzá a telepített lsfg-vk
# réteg ÉS a Lossless Scaling Lossless.dll-je (Steam-en vehető; máshol: LSFGVK_DLL_PATH=<mappa vagy dll>).
# Finomhangolás: VICTORY_LSFG_FLOW (0.25-1.0, alap 0.75), VICTORY_LSFG_PERF (alap 1: performance mód).
# A saját profil a cache-port/lsfg-vk.toml-ba kerül (a ~/.config/lsfg-vk/conf.toml érintetlen). A victory.exe a
# gyerekfolyamataiban kikapcsolja, és a host pipeline-okat külön tartja (cache-port/.../lsfg), mert a réteggel
# a vkd3d-proton más kulcsú pipeline-könyvtárat ad. Nélküle (alap): DISABLE_LSFGVK=1, sosem kapcsol be magától.
if [[ ${VICTORY_LSFG:-0} =~ ^[2-9]$ ]]; then
    if ! ls "$HOME"/.local/share/vulkan/implicit_layer.d/VkLayer_LSFGVK*.json /usr/share/vulkan/implicit_layer.d/VkLayer_LSFGVK*.json >/dev/null 2>&1; then
        echo "VICTORY_LSFG: nincs lsfg-vk Vulkan-réteg telepítve" >&2; exit 1
    fi
    if [[ -z ${LSFGVK_DLL_PATH:-} ]] && ! ls "$HOME"/.local/share/Steam/steamapps/common/"Lossless Scaling"/Lossless.dll \
        "$HOME"/.steam/steam/steamapps/common/"Lossless Scaling"/Lossless.dll /mnt/*/SteamLibrary/steamapps/common/"Lossless Scaling"/Lossless.dll >/dev/null 2>&1; then
        echo "VICTORY_LSFG: nem találom a Lossless.dll-t (Lossless Scaling); LSFGVK_DLL_PATH=<útvonal> megadható" >&2; exit 1
    fi
    lsfg_conf="$HERE/cache-port/lsfg-vk.toml"
    cat >"$lsfg_conf" <<EOF
version = 2

[global]
allow_fp16 = true
log_level = "info"

[[profile]]
active_in = [ "victory.exe", "wine64-preloader", "wine-preloader" ]
flow_scale = ${VICTORY_LSFG_FLOW:-0.75}
multiplier = ${VICTORY_LSFG}
name = "VIctory"
override_present_mode = true
pacing_mode = "vsync"
performance_mode = $([[ ${VICTORY_LSFG_PERF:-1} == 1 ]] && echo true || echo false)
preserve_swapchain_image_count = false
EOF
    unset DISABLE_LSFGVK
    export LSFGVK_CONFIG="$lsfg_conf" LSFGVK_PROFILE=VIctory
    # Az FSR3 frame generation és ez együtt nem kell.
    export VICTORY_FRAMEGEN=0
else
    export DISABLE_LSFGVK=1
fi
# 2026-12-03: a direkt frame generation alapból KI (a felhasználó szerint inkább hátráltat); bekapcsolás: VICTORY_FRAMEGEN_DIRECT=1.
# (Az lsfg-vk vagy a proxy FG (VICTORY_FRAMEGEN=1) mellett nem.)
if [[ ${VICTORY_LSFG:-0} =~ ^[2-9]$ || ${VICTORY_FRAMEGEN:-0} == 1 ]]; then
    export VICTORY_FRAMEGEN_DIRECT=0
fi
export VICTORY_FRAMEGEN_DIRECT="${VICTORY_FRAMEGEN_DIRECT:-0}"
if [[ $VICTORY_FRAMEGEN_DIRECT == 1 ]]; then
    export VKD3D_SWAPCHAIN_LATENCY_FRAMES="${VKD3D_SWAPCHAIN_LATENCY_FRAMES:-6}"
fi
drv_src="$HERE/fidelityfx/amdxcffx64.dll" drv_dst="$WINEPREFIX_DIR/drive_c/windows/system32/amdxcffx64.dll"
if [[ -f $drv_src && -d ${drv_dst%/*} ]] && ! cmp -s "$drv_src" "$drv_dst"; then cp -f "$drv_src" "$drv_dst"; fi
dc_src="$HERE/tools/d3dcompiler/d3dcompiler_47.dll" dc_dst="$WINEPREFIX_DIR/drive_c/windows/system32/d3dcompiler_47.dll"
if [[ -f $dc_src && -d ${dc_dst%/*} ]] && ! cmp -s "$dc_src" "$dc_dst"; then cp -f "$dc_src" "$dc_dst.new" && mv -f "$dc_dst.new" "$dc_dst"; fi

[[ -f $GAME_EXE_SAVED ]] || { echo "Nincs meg a játék exe: '$GAME_EXE_SAVED' (linux.conf)" >&2; exit 1; }
stamp=$(date +%s%3N)
log="$HERE/logs/run-$stamp-port.log" bat="$HERE/logs/run-$stamp-port.bat"
printf '@echo off\r\n"%s" run "%s" --execute --console series-x > "%s" 2>&1\r\n' \
    "$(to_win "${VICTORY_EXE:-$HERE/victory.exe}")" "$(to_win "$GAME_EXE_SAVED")" "$(to_win "$log")" >"$bat"
to_win "$log" >"$HERE/logs/latest.txt"
echo "Napló: $log  (preset: $preset)"
umu-run cmd.exe /c "$(to_win "$bat")"
status=$?
rm -f "$bat"
exit $status

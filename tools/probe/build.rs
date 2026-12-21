//! Як у `app/build.rs`: на Linux бінарний файл шукає бібліотеки FFmpeg спершу поруч із собою (`$ORIGIN/lib`
//! — пакет `scripts/package-linux.sh`), далі в локальній збірці (`FFMPEG_DIR/lib`,
//! RUNPATH), а не в системних: системна збірка Fedora (libavcodec-free) не має
//! декодера H.265, і без `source third_party/ffmpeg/env.sh` основний потік не
//! відкривався («Decoder not found»). `HIKVIEW_PORTABLE=1` (збірка пакета) — лише
//! `$ORIGIN/lib`, без шляху до каталогу, де збирали.
fn main() {
    println!("cargo:rerun-if-env-changed=FFMPEG_DIR");
    println!("cargo:rerun-if-env-changed=HIKVIEW_PORTABLE");
    let linux = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux");
    if !linux {
        return;
    }
    let portable = std::env::var("HIKVIEW_PORTABLE").is_ok_and(|v| v == "1");
    let mut paths = vec!["$ORIGIN/lib".to_string()];
    if let (false, Ok(dir)) = (portable, std::env::var("FFMPEG_DIR")) {
        paths.push(format!("{dir}/lib"));
    }
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", paths.join(":"));
}

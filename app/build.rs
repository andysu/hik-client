//! На Linux бінарний файл шукає бібліотеки FFmpeg спершу в локальній збірці
//! (`FFMPEG_DIR/lib`, RUNPATH), а не в системних: системна збірка Fedora
//! (libavcodec-free) не має декодера H.265, і без `source third_party/ffmpeg/env.sh`
//! основний потік не відкривався («Decoder not found»).
fn main() {
    println!("cargo:rerun-if-env-changed=FFMPEG_DIR");
    let linux = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux");
    if let (true, Ok(dir)) = (linux, std::env::var("FFMPEG_DIR")) {
        println!("cargo:rustc-link-arg=-Wl,-rpath,{dir}/lib");
    }
}

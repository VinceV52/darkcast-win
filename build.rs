use std::env;
use std::fs::File;
use std::path::PathBuf;

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    println!("cargo:rerun-if-changed=assets/icon.png");

    let src = image::open("assets/icon.png").expect("failed to load assets/icon.png");
    let mut icon_dir = ico::IconDir::new(ico::ResourceType::Icon);

    for size in [16u32, 32, 48, 256] {
        let resized = src
            .resize_exact(size, size, image::imageops::FilterType::Lanczos3)
            .to_rgba8();
        let entry_img = ico::IconImage::from_rgba_data(size, size, resized.into_raw());
        let entry =
            ico::IconDirEntry::encode(&entry_img).expect("failed to encode ICO layer");
        icon_dir.add_entry(entry);
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR must be set"));
    let ico_path = out_dir.join("icon.ico");
    let mut file = File::create(&ico_path).expect("failed to create OUT_DIR/icon.ico");
    icon_dir
        .write(&mut file)
        .expect("failed to write OUT_DIR/icon.ico");
    drop(file);

    let mut res = winresource::WindowsResource::new();
    res.set_icon(ico_path.to_str().expect("icon.ico path must be valid UTF-8"));
    res.set("ProductName", "Darkcast");
    res.set("FileDescription", "Darkcast Launcher");
    res.compile().expect("failed to compile Windows icon resource");
}

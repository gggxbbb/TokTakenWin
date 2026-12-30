use std::fs;

fn main() {
    let mut icon = ico::IconDir::new(ico::ResourceType::Icon);
    for size in [16,32,48,64,128,256] {
        let mut pixels = Vec::new();
        for y in 0..size {
            for x in 0..size {
                let u = (x as f32 + 0.5) / size as f32;
                let v = (y as f32 + 0.5) / size as f32;
                let d = ((u-0.5).abs()-0.28).max(0.0).hypot(((v-0.5).abs()-0.28).max(0.0));
                let bars = [(0.20,0.52),(0.43,0.22),(0.66,0.37)];
                let rgba = if d > 0.205 { [0,0,0,0] }
                    else if bars.iter().any(|&(left,top)| u >= left && u < left+0.14 && v >= top && v < 0.78) { [255,255,255,255] }
                    else { [213,78,0,255] };
                pixels.extend_from_slice(&rgba);
            }
        }
        icon.add_entry(ico::IconDirEntry::encode(&ico::IconImage::from_rgba_data(size,size,pixels)).unwrap());
    }
    let mut bytes = vec![];
    icon.write(&mut bytes).unwrap();
    fs::create_dir_all("icons").unwrap();
    if fs::read("icons/icon.ico").as_deref().ok()!=Some(bytes.as_slice()) {
        fs::write("icons/icon.ico", bytes).unwrap();
    }
    tauri_build::build()
}

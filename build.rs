use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let ico_bytes = build_multi_size_ico(&[32, 64, 256]);
    let ico_path = out_dir.join("blade-ctl.ico");
    fs::write(&ico_path, &ico_bytes).expect("write blade-ctl.ico");

    // Also keep a copy in assets/icon.ico for repository/documentation use
    if let Ok(manifest_dir) = env::var("CARGO_MANIFEST_DIR") {
        let assets_dir = Path::new(&manifest_dir).join("assets");
        let _ = fs::create_dir_all(&assets_dir);
        let _ = fs::write(assets_dir.join("icon.ico"), &ico_bytes);
    }

    let ico_escaped = ico_path.to_string_lossy().replace('\\', "\\\\");
    let rc_content = format!(
        r#"#pragma code_page(65001)
1 ICON "{ico_escaped}"

1 VERSIONINFO
FILEVERSION 1,1,1,0
PRODUCTVERSION 1,1,1,0
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "CompanyName", "Blade Control Open Source"
            VALUE "FileDescription", "Blade Control — Razer Blade 15 (RZ09-0485)"
            VALUE "FileVersion", "1.1.1.0"
            VALUE "InternalName", "blade-ctl"
            VALUE "LegalCopyright", "GNU GPL v3.0"
            VALUE "OriginalFilename", "blade-ctl.exe"
            VALUE "ProductName", "Blade Control"
            VALUE "ProductVersion", "1.1.1"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#
    );

    let rc_path = out_dir.join("blade-ctl.rc");
    let res_path = out_dir.join("blade-ctl.res");
    fs::write(&rc_path, rc_content).expect("write blade-ctl.rc");

    if let Some(rc_exe) = find_windows_rc_exe() {
        let status = Command::new(rc_exe)
            .args([
                "/nologo",
                "/fo",
                &res_path.to_string_lossy(),
                &rc_path.to_string_lossy(),
            ])
            .status();
        if matches!(status, Ok(s) if s.success()) && res_path.exists() {
            println!("cargo:rustc-link-arg-bins={}", res_path.display());
        }
    }
}

fn find_windows_rc_exe() -> Option<PathBuf> {
    if let Ok(status) = Command::new("rc.exe").arg("/?").output() {
        if !status.stdout.is_empty() || !status.stderr.is_empty() {
            return Some(PathBuf::from("rc.exe"));
        }
    }

    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let entries = fs::read_dir(kits_bin).ok()?;
    let mut versions: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|d| d.path()))
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();
    versions.reverse();

    for ver_dir in versions {
        let candidate = ver_dir.join("x64").join("rc.exe");
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

fn render_icon_bgra(size: u32) -> Vec<u8> {
    let mut bgra = vec![0u8; (size * size * 4) as usize];
    let scale = size as f32 / 32.0;

    for y in 0..size {
        for x in 0..size {
            let idx = ((y * size + x) * 4) as usize;
            // Sample in normalized 32x32 coordinate space for identical crisp geometry at any DPI
            let nx = (x as f32 + 0.5) / scale;
            let ny = (y as f32 + 0.5) / scale;
            let dx = nx - 16.0;
            let dy = ny - 16.0;
            let dist = (dx * dx + dy * dy).sqrt();

            if dist <= 14.8 {
                let edge_aa = ((14.8 - dist) * scale).clamp(0.0, 1.0);
                let mut r = 18u8;
                let mut g = 20u8;
                let mut b = 22u8;
                let a = (edge_aa * 255.0).round() as u8;

                // Emerald-green outer ring
                if (11.6..=14.1).contains(&dist) {
                    r = 68;
                    g = 214;
                    b = 44;
                }

                // Classic 'B' emblem in center
                let bx = nx;
                let by = ny;
                let in_stem = (10.0..=13.0).contains(&bx) && (9.0..=23.0).contains(&by);
                let in_top_bar = (12.0..=19.8).contains(&bx) && (9.0..=11.8).contains(&by);
                let in_mid_bar = (12.0..=19.8).contains(&bx) && (14.8..=17.0).contains(&by);
                let in_bot_bar = (12.0..=20.8).contains(&bx) && (20.2..=23.0).contains(&by);
                let in_top_arc = (19.0..=21.8).contains(&bx) && (10.2..=15.6).contains(&by);
                let in_bot_arc = (19.8..=22.8).contains(&bx) && (16.4..=21.8).contains(&by);

                if in_stem
                    || in_top_bar
                    || in_mid_bar
                    || in_bot_bar
                    || in_top_arc
                    || in_bot_arc
                {
                    r = 68;
                    g = 214;
                    b = 44;
                }

                bgra[idx] = b;
                bgra[idx + 1] = g;
                bgra[idx + 2] = r;
                bgra[idx + 3] = a;
            }
        }
    }
    bgra
}

fn build_dib_entry(size: u32) -> Vec<u8> {
    let bgra = render_icon_bgra(size);
    let and_row_bytes = ((size + 31) / 32) * 4;
    let xor_bytes = size * size * 4;
    let and_bytes = and_row_bytes * size;
    let mut dib = Vec::with_capacity((40 + xor_bytes + and_bytes) as usize);

    // BITMAPINFOHEADER (40 bytes)
    dib.extend_from_slice(&40u32.to_le_bytes()); // biSize
    dib.extend_from_slice(&(size as i32).to_le_bytes()); // biWidth
    dib.extend_from_slice(&((size * 2) as i32).to_le_bytes()); // biHeight (XOR + AND)
    dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    dib.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    dib.extend_from_slice(&(xor_bytes + and_bytes).to_le_bytes()); // biSizeImage
    dib.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    dib.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    dib.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    dib.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant

    // Bottom-up BGRA XOR bitmap
    for y in (0..size).rev() {
        let row_start = (y * size * 4) as usize;
        let row_end = row_start + (size * 4) as usize;
        dib.extend_from_slice(&bgra[row_start..row_end]);
    }

    // Bottom-up 1-bpp AND mask (1 = transparent where alpha == 0)
    for y in (0..size).rev() {
        let mut mask_row = vec![0u8; and_row_bytes as usize];
        for x in 0..size {
            let alpha = bgra[((y * size + x) * 4 + 3) as usize];
            if alpha == 0 {
                let byte_idx = (x / 8) as usize;
                let bit_idx = 7 - (x % 8);
                mask_row[byte_idx] |= 1u8 << bit_idx;
            }
        }
        dib.extend_from_slice(&mask_row);
    }

    dib
}

fn build_multi_size_ico(sizes: &[u32]) -> Vec<u8> {
    let dibs: Vec<Vec<u8>> = sizes.iter().map(|&s| build_dib_entry(s)).collect();
    let count = sizes.len() as u16;
    let mut ico = Vec::new();

    // ICONDIR (6 bytes)
    ico.extend_from_slice(&0u16.to_le_bytes()); // idReserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // idType = 1 (ICO)
    ico.extend_from_slice(&count.to_le_bytes()); // idCount

    let mut offset = 6u32 + (sizes.len() as u32) * 16;
    for (i, &size) in sizes.iter().enumerate() {
        let dim_byte = if size >= 256 { 0u8 } else { size as u8 };
        let data_len = dibs[i].len() as u32;
        ico.push(dim_byte); // bWidth
        ico.push(dim_byte); // bHeight
        ico.push(0); // bColorCount
        ico.push(0); // bReserved
        ico.extend_from_slice(&1u16.to_le_bytes()); // wPlanes
        ico.extend_from_slice(&32u16.to_le_bytes()); // wBitCount
        ico.extend_from_slice(&data_len.to_le_bytes()); // dwBytesInRes
        ico.extend_from_slice(&offset.to_le_bytes()); // dwImageOffset
        offset += data_len;
    }

    for dib in dibs {
        ico.extend_from_slice(&dib);
    }
    ico
}

//! Embeds the exe's icon (`assets/icon.ico`), its version info (from `Cargo.toml`) and its
//! application manifest as Windows resources.
//!
//! The usual crates (`winresource`, `embed-resource`) need `windres` from a full MinGW install on
//! the GNU toolchain, which Rust's bundled MinGW does not ship. So this script writes the compiled
//! resources itself: a COFF object with a `.rsrc` section, which both GNU `ld` and MSVC `link.exe`
//! put in the exe's resource directory.

use std::path::PathBuf;

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;
const RT_MANIFEST: u16 = 24;
/// `CREATEPROCESS_MANIFEST_RESOURCE_ID`: the manifest the loader reads for an exe.
const PROCESS_MANIFEST: u16 = 1;
const LANG_NEUTRAL: u16 = 0x0000;
const LANG_EN_US: u16 = 0x0409;
/// The Unicode code page, paired with `LANG_EN_US` in the version info's translation.
const CP_UNICODE: u16 = 0x04B0;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // The machine type and its "32-bit address without image base" relocation.
    let (machine, reloc) = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86_64") => (0x8664u16, 0x0003u16),
        Ok("aarch64") => (0xAA64, 0x0002),
        Ok("x86") => (0x014C, 0x0007),
        other => {
            println!("cargo:warning=no icon, version info or manifest for target arch {other:?}");
            return;
        }
    };

    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico = std::fs::read(manifest.join("assets/icon.ico")).expect("read assets/icon.ico");
    let mut resources = icon_resources(&ico, 1);
    resources.push(Resource {
        kind: RT_VERSION,
        id: 1,
        lang: LANG_EN_US,
        data: version_info(),
    });
    resources.push(Resource {
        kind: RT_MANIFEST,
        id: PROCESS_MANIFEST,
        lang: LANG_EN_US,
        data: MANIFEST.as_bytes().to_vec(),
    });

    let (section, relocs) = rsrc_section(resources);
    let object = coff_object(machine, reloc, &section, &relocs);
    let ext = if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        "obj"
    } else {
        "o"
    };
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join(format!("resources.{ext}"));
    std::fs::write(&out, object).expect("write the resource object");
    println!("cargo:rustc-link-arg-bins={}", out.display());
}

struct Resource {
    kind: u16,
    id: u16,
    lang: u16,
    data: Vec<u8>,
}

/// The application manifest: only the execution level, as the invoking user (no elevation, no
/// UI access). An exe without one is checked by Windows' installer detection and looks less
/// trustworthy to antivirus heuristics. Nothing else (supported OS, DPI awareness, common
/// controls 6): those would change how the dock runs.
const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
</assembly>
"#;

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// An `.ico` file as resources: one `RT_ICON` per image, and the `RT_GROUP_ICON` (id `group`)
/// that lists them. The first group icon is the one Explorer shows for the exe.
fn icon_resources(ico: &[u8], group: u16) -> Vec<Resource> {
    assert!(
        ico.len() >= 6 && u16_at(ico, 0) == 0 && u16_at(ico, 2) == 1,
        "not an .ico file"
    );
    let count = u16_at(ico, 4) as usize;
    let mut dir = Vec::with_capacity(6 + 14 * count);
    dir.extend_from_slice(&[0, 0, 1, 0]);
    dir.extend_from_slice(&(count as u16).to_le_bytes());
    let mut out = Vec::with_capacity(count + 1);
    for i in 0..count {
        let entry = &ico[6 + 16 * i..6 + 16 * (i + 1)];
        let (size, offset) = (u32_at(entry, 8) as usize, u32_at(entry, 12) as usize);
        let id = (i + 1) as u16;
        // GRPICONDIRENTRY: the ICONDIRENTRY's first 12 bytes, then the RT_ICON id.
        dir.extend_from_slice(&entry[..12]);
        dir.extend_from_slice(&id.to_le_bytes());
        out.push(Resource {
            kind: RT_ICON,
            id,
            lang: LANG_NEUTRAL,
            data: ico[offset..offset + size].to_vec(),
        });
    }
    out.push(Resource {
        kind: RT_GROUP_ICON,
        id: group,
        lang: LANG_NEUTRAL,
        data: dir,
    });
    out
}

fn utf16z(s: &str) -> Vec<u8> {
    s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

fn pad4(b: &mut Vec<u8>) {
    while b.len() % 4 != 0 {
        b.push(0);
    }
}

/// One node of a `VS_VERSIONINFO` tree: length, value length, type, key, value, children.
fn version_block(key: &str, kind: u16, value_len: u16, value: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
    let mut b = vec![0, 0];
    b.extend_from_slice(&value_len.to_le_bytes());
    b.extend_from_slice(&kind.to_le_bytes());
    b.extend_from_slice(&utf16z(key));
    pad4(&mut b);
    b.extend_from_slice(value);
    for child in children {
        pad4(&mut b);
        b.extend_from_slice(child);
    }
    let len = b.len() as u16;
    b[..2].copy_from_slice(&len.to_le_bytes());
    b
}

fn version_string(key: &str, value: &str) -> Vec<u8> {
    let text = utf16z(value);
    version_block(key, 1, (text.len() / 2) as u16, &text, &[])
}

/// The `VS_VERSIONINFO` resource: what Explorer's Details tab and Task Manager read.
fn version_info() -> Vec<u8> {
    let env = |name: &str| std::env::var(name).unwrap_or_default();
    let part = |name: &str| env(name).parse::<u32>().unwrap_or(0) & 0xFFFF;
    let (major, minor, patch) = (
        part("CARGO_PKG_VERSION_MAJOR"),
        part("CARGO_PKG_VERSION_MINOR"),
        part("CARGO_PKG_VERSION_PATCH"),
    );
    let version = env("CARGO_PKG_VERSION");
    let name = env("CARGO_PKG_NAME");
    let description = env("CARGO_PKG_DESCRIPTION");
    let prerelease = !env("CARGO_PKG_VERSION_PRE").is_empty();

    let mut fixed = Vec::with_capacity(52);
    for dword in [
        0xFEEF04BD,                       // dwSignature
        0x0001_0000,                      // dwStrucVersion
        (major << 16) | minor,            // dwFileVersionMS
        patch << 16,                      // dwFileVersionLS
        (major << 16) | minor,            // dwProductVersionMS
        patch << 16,                      // dwProductVersionLS
        0x3F,                             // dwFileFlagsMask
        if prerelease { 0x2 } else { 0 }, // dwFileFlags: VS_FF_PRERELEASE
        0x0004_0004,                      // dwFileOS: VOS_NT_WINDOWS32
        0x1,                              // dwFileType: VFT_APP
        0,                                // dwFileSubtype
        0,                                // dwFileDateMS
        0,                                // dwFileDateLS
    ] {
        fixed.extend_from_slice(&u32::to_le_bytes(dword));
    }

    let mut strings = vec![
        version_string("FileDescription", &name),
        version_string("FileVersion", &version),
        version_string("InternalName", &name),
        version_string("OriginalFilename", &format!("{name}.exe")),
        version_string("ProductName", &name),
        version_string("ProductVersion", &version),
    ];
    if !description.is_empty() {
        strings.push(version_string("Comments", &description));
    }
    let table_key = format!("{LANG_EN_US:04X}{CP_UNICODE:04X}");
    let table = version_block(&table_key, 1, 0, &[], &strings);
    let string_info = version_block("StringFileInfo", 1, 0, &[], &[table]);
    let translation: Vec<u8> = [LANG_EN_US, CP_UNICODE]
        .into_iter()
        .flat_map(u16::to_le_bytes)
        .collect();
    let var = version_block("Translation", 0, translation.len() as u16, &translation, &[]);
    let var_info = version_block("VarFileInfo", 1, 0, &[], &[var]);
    version_block(
        "VS_VERSION_INFO",
        0,
        fixed.len() as u16,
        &fixed,
        &[string_info, var_info],
    )
}

fn push_dir(b: &mut Vec<u8>, id_entries: usize) {
    b.extend_from_slice(&[0; 12]); // Characteristics, TimeDateStamp, MajorVersion, MinorVersion
    b.extend_from_slice(&0u16.to_le_bytes()); // NumberOfNamedEntries
    b.extend_from_slice(&(id_entries as u16).to_le_bytes());
}

fn push_entry(b: &mut Vec<u8>, id: u16, offset: usize, subdir: bool) {
    b.extend_from_slice(&u32::from(id).to_le_bytes());
    let flag = if subdir { 0x8000_0000 } else { 0 };
    b.extend_from_slice(&(offset as u32 | flag).to_le_bytes());
}

/// The `.rsrc` section: the type / id / language directory tree, the data entries, then the data,
/// laid out as `cvtres` does. Returns it with the offsets of the data entries' RVA fields, which
/// the linker fills in through relocations.
fn rsrc_section(mut resources: Vec<Resource>) -> (Vec<u8>, Vec<u32>) {
    resources.sort_by_key(|r| (r.kind, r.id, r.lang));
    // Types, then (type, id) pairs, each with the index range of its children.
    let mut kinds: Vec<(u16, Vec<usize>)> = Vec::new();
    let mut names: Vec<(u16, Vec<usize>)> = Vec::new();
    for (i, r) in resources.iter().enumerate() {
        let new_name = i == 0 || {
            let prev = &resources[i - 1];
            (prev.kind, prev.id) != (r.kind, r.id)
        };
        if new_name {
            if kinds.last().is_none_or(|(k, _)| *k != r.kind) {
                kinds.push((r.kind, Vec::new()));
            }
            kinds.last_mut().unwrap().1.push(names.len());
            names.push((r.id, Vec::new()));
        }
        names.last_mut().unwrap().1.push(i);
    }

    let dir_size = |entries: usize| 16 + 8 * entries;
    let root = dir_size(kinds.len());
    let mut name_dirs = Vec::new();
    let mut at = root;
    for (_, children) in &kinds {
        name_dirs.push(at);
        at += dir_size(children.len());
    }
    let mut lang_dirs = Vec::new();
    for (_, children) in &names {
        lang_dirs.push(at);
        at += dir_size(children.len());
    }
    let data_entries = at;
    let mut data_at = Vec::new();
    at += 16 * resources.len();
    for r in &resources {
        at = at.next_multiple_of(8);
        data_at.push(at);
        at += r.data.len();
    }

    let mut b = Vec::with_capacity(at);
    push_dir(&mut b, kinds.len());
    for (i, (kind, _)) in kinds.iter().enumerate() {
        push_entry(&mut b, *kind, name_dirs[i], true);
    }
    for (_, children) in &kinds {
        push_dir(&mut b, children.len());
        for &n in children {
            push_entry(&mut b, names[n].0, lang_dirs[n], true);
        }
    }
    for (_, children) in &names {
        push_dir(&mut b, children.len());
        for &leaf in children {
            push_entry(&mut b, resources[leaf].lang, data_entries + 16 * leaf, false);
        }
    }
    let mut relocs = Vec::with_capacity(resources.len());
    for (i, r) in resources.iter().enumerate() {
        relocs.push(b.len() as u32);
        b.extend_from_slice(&(data_at[i] as u32).to_le_bytes()); // OffsetToData, relocated to an RVA
        b.extend_from_slice(&(r.data.len() as u32).to_le_bytes());
        b.extend_from_slice(&[0; 8]); // CodePage, Reserved
    }
    for (i, r) in resources.iter().enumerate() {
        b.resize(data_at[i], 0);
        b.extend_from_slice(&r.data);
    }
    (b, relocs)
}

/// A COFF object holding one `.rsrc` section. Each relocation points at the section's own
/// symbol, with the offset into the section stored in place (as assemblers emit them).
fn coff_object(machine: u16, reloc_type: u16, section: &[u8], relocs: &[u32]) -> Vec<u8> {
    let raw_at = 20 + 40;
    let relocs_at = raw_at + section.len();
    let symbols_at = relocs_at + 10 * relocs.len();
    let mut b = Vec::with_capacity(symbols_at + 2 * 18 + 4);
    // IMAGE_FILE_HEADER
    b.extend_from_slice(&machine.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes()); // NumberOfSections
    b.extend_from_slice(&0u32.to_le_bytes()); // TimeDateStamp: 0, for reproducible builds
    b.extend_from_slice(&(symbols_at as u32).to_le_bytes());
    b.extend_from_slice(&2u32.to_le_bytes()); // NumberOfSymbols: the section symbol and its aux record
    b.extend_from_slice(&0u16.to_le_bytes()); // SizeOfOptionalHeader
    b.extend_from_slice(&0u16.to_le_bytes()); // Characteristics
    // IMAGE_SECTION_HEADER
    b.extend_from_slice(b".rsrc\0\0\0");
    b.extend_from_slice(&0u32.to_le_bytes()); // VirtualSize
    b.extend_from_slice(&0u32.to_le_bytes()); // VirtualAddress
    b.extend_from_slice(&(section.len() as u32).to_le_bytes());
    b.extend_from_slice(&(raw_at as u32).to_le_bytes());
    b.extend_from_slice(&(relocs_at as u32).to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes()); // PointerToLinenumbers
    b.extend_from_slice(&(relocs.len() as u16).to_le_bytes());
    b.extend_from_slice(&0u16.to_le_bytes()); // NumberOfLinenumbers
    b.extend_from_slice(&0x4000_0040u32.to_le_bytes()); // INITIALIZED_DATA | MEM_READ
    b.extend_from_slice(section);
    for &offset in relocs {
        b.extend_from_slice(&offset.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes()); // SymbolTableIndex: the section symbol
        b.extend_from_slice(&reloc_type.to_le_bytes());
    }
    // The section symbol (IMAGE_SYM_CLASS_STATIC) and its section-definition aux record.
    b.extend_from_slice(b".rsrc\0\0\0");
    b.extend_from_slice(&0u32.to_le_bytes()); // Value
    b.extend_from_slice(&1i16.to_le_bytes()); // SectionNumber
    b.extend_from_slice(&0u16.to_le_bytes()); // Type
    b.push(3); // StorageClass
    b.push(1); // NumberOfAuxSymbols
    b.extend_from_slice(&(section.len() as u32).to_le_bytes());
    b.extend_from_slice(&(relocs.len() as u16).to_le_bytes());
    b.extend_from_slice(&[0; 12]); // NumberOfLinenumbers, CheckSum, Number, Selection, padding
    b.extend_from_slice(&4u32.to_le_bytes()); // an empty string table
    b
}

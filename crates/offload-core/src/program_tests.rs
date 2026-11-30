use super::*;

/// A small ELF file of `class` and `endian`: the ELF header, one program
/// header of each type in `segments` (an interpreter segment holds
/// `interpreter` with its NUL), then the interpreter bytes.
fn elf(class: Class, endian: Endian, segments: &[u32], interpreter: &[u8]) -> Vec<u8> {
    let put = |bytes: &mut Vec<u8>, at: usize, len: usize, value: u64| {
        let be = value.to_be_bytes();
        let field = &be[8 - len..];
        let range = &mut bytes[at..at + len];
        match endian {
            Endian::Big => range.copy_from_slice(field),
            Endian::Little => range
                .iter_mut()
                .zip(field.iter().rev())
                .for_each(|(byte, value)| *byte = *value),
        }
    };
    let (header_len, entry) = match class {
        Class::Elf32 => (52, 32),
        Class::Elf64 => (64, 56),
    };
    let interp_at = header_len + entry * segments.len();
    let mut bytes = vec![0; interp_at];
    bytes[..4].copy_from_slice(b"\x7fELF");
    bytes[4] = match class {
        Class::Elf32 => 1,
        Class::Elf64 => 2,
    };
    bytes[5] = match endian {
        Endian::Little => 1,
        Endian::Big => 2,
    };
    let count = segments.len() as u64;
    match class {
        Class::Elf32 => {
            put(&mut bytes, 0x1c, 4, header_len as u64);
            put(&mut bytes, 0x2a, 2, entry as u64);
            put(&mut bytes, 0x2c, 2, count);
        }
        Class::Elf64 => {
            put(&mut bytes, 0x20, 8, header_len as u64);
            put(&mut bytes, 0x36, 2, entry as u64);
            put(&mut bytes, 0x38, 2, count);
        }
    }
    let interp_len = interpreter.len() as u64 + 1;
    for (index, &kind) in segments.iter().enumerate() {
        let at = header_len + index * entry;
        put(&mut bytes, at, 4, u64::from(kind));
        match class {
            Class::Elf32 => {
                put(&mut bytes, at + 4, 4, interp_at as u64);
                put(&mut bytes, at + 16, 4, interp_len);
            }
            Class::Elf64 => {
                put(&mut bytes, at + 8, 8, interp_at as u64);
                put(&mut bytes, at + 32, 8, interp_len);
            }
        }
    }
    bytes.extend_from_slice(interpreter);
    bytes.push(0);
    bytes
}

/// The interpreter of `file` as the client reads it.
fn interpreter_of(file: &[u8]) -> Option<&[u8]> {
    let layout = ElfLayout::parse(&file[..file.len().min(ElfLayout::HEADER_LEN)])?;
    let headers = layout.program_headers();
    let start = usize::try_from(headers.offset).expect("small fixture");
    let segment = layout.interpreter(&file[start..start + headers.len])?;
    let start = usize::try_from(segment.offset).expect("small fixture");
    Some(interpreter_path(&file[start..start + segment.len]))
}

const LOAD: u32 = 1;
const LOADER: &[u8] = b"/lib64/ld-linux-x86-64.so.2";

#[test]
fn a_dynamic_program_names_its_interpreter_in_each_class_and_byte_order() {
    for class in [Class::Elf32, Class::Elf64] {
        for endian in [Endian::Little, Endian::Big] {
            let file = elf(class, endian, &[LOAD, PT_INTERP, LOAD], LOADER);
            assert_eq!(interpreter_of(&file), Some(LOADER), "{class:?} {endian:?}");
        }
    }
}

#[test]
fn a_static_program_and_other_files_have_no_interpreter() {
    let file = elf(Class::Elf64, Endian::Little, &[LOAD, LOAD], LOADER);
    assert_eq!(interpreter_of(&file), None, "static: no PT_INTERP");

    assert!(ElfLayout::parse(b"#!/bin/sh\n").is_none());
    assert!(ElfLayout::parse(b"\x7fEL").is_none());
    let mut odd_class = elf(Class::Elf64, Endian::Little, &[PT_INTERP], LOADER);
    odd_class[4] = 3;
    assert!(ElfLayout::parse(&odd_class).is_none());
    let mut many = elf(Class::Elf64, Endian::Little, &[PT_INTERP], LOADER);
    many[0x38..0x3a].copy_from_slice(&PN_XNUM.to_le_bytes());
    assert!(ElfLayout::parse(&many).is_none(), "PN_XNUM");

    let long = vec![b'x'; INTERP_MAX];
    let file = elf(Class::Elf64, Endian::Little, &[PT_INTERP], &long);
    assert_eq!(interpreter_of(&file), None, "Linux refuses a longer path");
}

#[test]
fn the_program_of_run_is_the_one_executable_of_a_bin_or_an_example() {
    let artifact = |kind: &str, executable: &str| {
        format!(
            r#"{{"reason":"compiler-artifact","target":{{"kind":["{kind}"],"name":"x"}},"executable":{executable},"fresh":true}}"#
        )
    };
    let messages = |lines: &[String]| {
        let mut text = lines.join("\n");
        text.push_str("\n   Compiling noise\n{\"reason\":\"build-finished\",\"success\":true}\n");
        text.into_bytes()
    };
    let lib = artifact("lib", "null");
    let script = artifact("custom-build", "null");
    let bin = artifact("bin", r#""/w/target/debug/app""#);
    let example = artifact("example", r#""/w/target/debug/examples/demo""#);
    let other = artifact("bin", r#""/w/target/debug/tool""#);

    assert_eq!(
        run_program(&messages(&[lib.clone(), script, bin.clone()])).as_deref(),
        Some("/w/target/debug/app")
    );
    assert_eq!(
        run_program(&messages(&[example])).as_deref(),
        Some("/w/target/debug/examples/demo")
    );
    assert_eq!(
        run_program(&messages(&[bin.clone(), bin.clone()])).as_deref(),
        Some("/w/target/debug/app")
    );
    assert_eq!(
        run_program(&messages(&[bin, other])),
        None,
        "two programs: no guess"
    );
    assert_eq!(run_program(&messages(&[lib])), None);
    assert_eq!(run_program(b""), None);
}

#[test]
fn only_a_store_path_named_stub_ld_is_the_stub_loader() {
    const HASH: &str = "x3s75zb4sv65p0m8cs5mhgy4ai6ci474";
    for stub in [
        format!("/nix/store/{HASH}-stub-ld-x86_64-unknown-linux-musl"),
        format!("/nix/store/{HASH}-stub-ld"),
        format!("/other/store/{HASH}-stub-ld-aarch64-unknown-linux-musl/lib/ld.so"),
    ] {
        assert!(is_stub_loader(Path::new(&stub)), "{stub}");
    }
    for working in [
        format!("/nix/store/{HASH}-nix-ld-2.0.4/libexec/nix-ld"),
        format!("/nix/store/{HASH}-glibc-2.42/lib/ld-linux-x86-64.so.2"),
        format!("/nix/store/{HASH}-stub-ldx"),
        "/nix/store/short-stub-ld".to_owned(),
        "/usr/lib/stub-ld".to_owned(),
        "/lib64/ld-linux-x86-64.so.2".to_owned(),
    ] {
        assert!(!is_stub_loader(Path::new(&working)), "{working}");
    }
}

//! Privacy decisions and all preview readers stay with the opened object.

use super::{
    of, of_opened, of_with, open_preview, render, sandboxed, Picture, Preview, Subject, Until,
};
use crate::test_support::Directory;
use std::fs::{self, File};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::symlink;
use std::path::Path;

#[test]
fn a_plain_alias_cannot_preview_a_private_target_in_any_format() {
    let directory = Directory::new("preview-alias");
    let picture = crate::png::encode(1, 1, &[10, 20, 30, 255]).unwrap();
    for bytes in [
        b"private text".as_slice(),
        &picture,
        b"RIFF\0\0\0\0AVI LIST",
    ] {
        for name in [".env", "id_ed25519", "server.pem", ".ssh/notes.txt"] {
            directory.write(name, bytes);
            let alias = directory.join("notes.txt");
            symlink(directory.join(name), &alias).unwrap();
            assert_eq!(
                of_with(&alias, true, &Until::FOREVER, |_, _| {
                    panic!("a private target reached the converter")
                }),
                Preview::Withheld,
                "{name} through an ordinary-looking alias"
            );
            fs::remove_file(alias).unwrap();
        }
    }
    symlink(directory.join(".ssh"), directory.join("shared")).unwrap();
    assert_eq!(of(&directory.join("shared/notes.txt")), Preview::Withheld);
}

#[test]
fn ordinary_file_and_directory_aliases_keep_their_previews() {
    let directory = Directory::new("preview-ordinary-alias");
    directory.write("documents/notes.txt", b"ordinary words");
    symlink("documents/notes.txt", directory.join("alias.txt")).unwrap();
    symlink("documents", directory.join("folder")).unwrap();
    let picture = crate::png::encode(1, 1, &[10, 20, 30, 255]).unwrap();
    for bytes in [
        b"ordinary words".as_slice(),
        &picture,
        b"RIFF\0\0\0\0AVI LIST",
    ] {
        directory.write("documents/notes.txt", bytes);
        let preview = |name: &str| {
            of_with(&directory.join(name), true, &Until::FOREVER, |_, _| {
                Picture::new(1, 1, vec![0xff123456])
            })
        };
        let expected = preview("documents/notes.txt");
        assert!(!matches!(expected, Preview::Nothing | Preview::Withheld));
        assert_eq!(preview("alias.txt"), expected);
        assert_eq!(preview("folder/notes.txt"), expected);
    }

    // The apparent name still withholds even when its target is ordinary.
    symlink("documents/notes.txt", directory.join(".env")).unwrap();
    symlink("documents", directory.join("keys")).unwrap();
    assert_eq!(of(&directory.join(".env")), Preview::Withheld);
    assert_eq!(of(&directory.join("keys/notes.txt")), Preview::Withheld);
}

#[test]
fn text_pictures_and_conversion_read_the_checked_object_after_name_replacement() {
    let directory = Directory::new("preview-replaced-name");
    let picture = crate::png::encode(2, 1, &[10, 20, 30, 255, 40, 50, 60, 255]).unwrap();
    let path = directory.join("notes.txt");
    for bytes in [
        b"ordinary words".as_slice(),
        &picture,
        b"RIFF\0\0\0\0AVI LIST",
    ] {
        directory.write("original", bytes);
        symlink("original", &path).unwrap();
        let convert = |mut file: &File, _: Subject| {
            let mut opened = Vec::new();
            file.read_to_end(&mut opened).unwrap();
            assert_eq!(opened, bytes, "the converter received different bytes");
            Picture::new(1, 1, vec![0xff123456])
        };
        let expected = of_with(&path, true, &Until::FOREVER, convert);
        assert!(!matches!(expected, Preview::Nothing | Preview::Withheld));
        let file = open_preview(&path).unwrap();
        fs::rename(directory.join("original"), directory.join("kept")).unwrap();
        fs::remove_file(&path).unwrap();
        directory.write(".env", b"private replacement");
        symlink(".env", &path).unwrap();
        assert_eq!(
            of_opened(file, &path, true, &Until::FOREVER, convert),
            expected
        );
        assert_eq!(of(&path), Preview::Withheld);
        fs::remove_file(&path).unwrap();
    }
}

#[test]
fn a_deleted_target_keeps_its_private_name_rule() {
    let directory = Directory::new("preview-unlinked-target");
    for name in [".env", "id_ed25519", "server.pem"] {
        directory.write(name, b"private words");
        let file = File::open(directory.join(name)).unwrap();
        fs::remove_file(directory.join(name)).unwrap();
        let alias = directory.join("notes.txt");
        // descriptor-path: in-process the preview follows this test's own retained file.
        symlink(format!("/proc/self/fd/{}", file.as_raw_fd()), &alias).unwrap();
        assert_eq!(of(&alias), Preview::Withheld, "{name} after unlink");
        fs::remove_file(alias).unwrap();
    }
}

#[test]
fn a_converter_inherits_the_checked_file_instead_of_reopening_its_name() {
    let directory = Directory::new("preview-converter-input");
    let header = b"P7\nWIDTH 40\nHEIGHT 30\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n";
    let frame = [header.as_slice(), &[10, 20, 30, 255].repeat(40 * 30)].concat();
    directory.write("frame", &frame);
    let file = open_preview(&directory.join("frame")).unwrap();
    assert!(rustix::io::fcntl_getfd(&file)
        .unwrap()
        .contains(rustix::io::FdFlags::CLOEXEC));
    fs::rename(directory.join("frame"), directory.join("moved")).unwrap();
    directory.write(".env", b"private replacement");
    symlink(".env", directory.join("frame")).unwrap();

    // Uses /usr/bin/cat in the real converter sandbox so returned bytes identify the exact file
    // exposed to the sandbox without relying on a decoder or timing.
    let copied = |file: &File| {
        let command = sandboxed(Path::new("/usr/bin/cat"), file, |sandbox, input| {
            sandbox.arg(input);
        })
        .expect("the converter's sandbox");
        render(command, &seeddesk_wait::Forever)
    };
    let picture = copied(&file).expect("the converter read the original regular file");
    assert_eq!((picture.width(), picture.height()), (40, 30));
    assert!(picture.pixels().iter().all(|pixel| *pixel == 0xff0a141e));

    // Bubblewrap may refuse to bind a file nobody can reach by any name any
    // more, and then it has no picture; nothing else is read in its place.
    fs::remove_file(directory.join("moved")).unwrap();
    assert!(copied(&file).is_none_or(|picture| picture.pixel(0, 0) == 0xff0a141e));
}

#[test]
fn a_nonregular_target_is_not_opened_for_preview() {
    let directory = Directory::new("preview-nonregular");
    let pipe = directory.join("pipe");
    rustix::fs::mkfifoat(
        rustix::fs::CWD,
        &pipe,
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
    )
    .unwrap();
    assert_eq!(of(&pipe), Preview::Nothing);
    symlink("pipe", directory.join("alias")).unwrap();
    assert_eq!(of(&directory.join("alias")), Preview::Nothing);
    assert_eq!(of(&directory.path), Preview::Nothing);
}

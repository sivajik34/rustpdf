mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use rustpdf::PdfDocument;

/// A scratch directory that is removed at the end of the test.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("cli-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("form.pdf"), common::sample_form_pdf()).unwrap();
        std::fs::write(dir.join("five.pdf"), common::numbered_pages_pdf(5)).unwrap();
        Dir(dir)
    }

    fn run_env(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_rustpdf"))
            .args(args)
            .current_dir(&self.0)
            .env_remove("RUSTPDF_PASSWORD")
            .env_remove("RUSTPDF_NEW_PASSWORD")
            .envs(env.iter().copied())
            .output()
            .unwrap()
    }

    /// Run a command that must succeed; returns its output.
    fn ok(&self, args: &[&str]) -> String {
        let out = self.run_env(args, &[]);
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    /// Run a command that must fail; returns the message.
    fn fails(&self, args: &[&str]) -> String {
        let out = self.run_env(args, &[]);
        assert!(!out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stderr).unwrap()
    }

    fn doc(&self, name: &str) -> PdfDocument {
        PdfDocument::open(self.0.join(name)).unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn forms_and_redaction() {
    let dir = Dir::new("forms");
    dir.ok(&[
        "fill",
        "form.pdf",
        "name=Jane Doe",
        "agree=true",
        "langs=Rust,Go",
        "-o",
        "a.pdf",
    ]);
    let info = dir.ok(&["info", "a.pdf"]);
    assert!(info.contains("name (Text) = Jane Doe"), "{info}");
    assert!(info.contains("langs (ListBox) = Rust,Go"), "{info}");
    dir.ok(&["flatten", "a.pdf", "-o", "b.pdf"]);
    assert!(dir.ok(&["text", "b.pdf"]).contains("Jane Doe"));

    dir.ok(&[
        "redact",
        "b.pdf",
        "jane doe",
        "123-45-6789",
        "--ignore-case",
        "-o",
        "c.pdf",
    ]);
    let text = dir.ok(&["text", "c.pdf"]);
    assert!(!text.contains("Jane") && !text.contains("6789"), "{text}");
    // A typo must not produce a file that looks redacted.
    let e = dir.fails(&["redact", "b.pdf", "Jane Doe", "Jnae", "-o", "d.pdf"]);
    assert!(e.contains("`Jnae` was not found"), "{e}");
    assert!(!dir.0.join("d.pdf").exists());
}

#[test]
fn page_commands() {
    let dir = Dir::new("pages");
    dir.ok(&["pages", "five.pdf", "--pages", "4-,1", "-o", "a.pdf"]);
    assert_eq!(dir.ok(&["text", "a.pdf"]), "Page 4\n\nPage 5\n\nPage 1\n");
    dir.ok(&["merge", "a.pdf", "five.pdf", "-o", "b.pdf"]);
    assert_eq!(dir.doc("b.pdf").page_count(), 8);
    dir.ok(&["split", "five.pdf", "--every", "2", "-o", "part"]);
    assert_eq!(dir.doc("part3.pdf").page_count(), 1);
    dir.ok(&["rotate", "five.pdf", "-90", "--pages", "2", "-o", "c.pdf"]);
    dir.ok(&[
        "stamp",
        "five.pdf",
        "{page}/{pages}",
        "--at",
        "bottom",
        "-o",
        "d.pdf",
    ]);
    assert_eq!(dir.ok(&["text", "d.pdf", "--pages", "2"]), "Page 2\n2/5\n");
    assert!(
        dir.fails(&["text", "five.pdf", "--pages", "3-9"])
            .contains("5 page(s)")
    );
}

#[test]
fn passwords() {
    let dir = Dir::new("passwords");
    let enc = ["encrypt", "five.pdf", "-o", "enc.pdf"];
    assert!(dir.fails(&enc).contains("RUSTPDF_NEW_PASSWORD"));
    let out = dir.run_env(&enc, &[("RUSTPDF_NEW_PASSWORD", "test-pw")]);
    assert!(out.status.success(), "{out:?}");
    assert!(dir.fails(&["text", "enc.pdf"]).contains("RUSTPDF_PASSWORD"));
    let dec = ["decrypt", "enc.pdf", "-o", "dec.pdf"];
    assert!(
        !dir.run_env(&dec, &[("RUSTPDF_PASSWORD", "no")])
            .status
            .success()
    );
    let out = dir.run_env(&dec, &[("RUSTPDF_PASSWORD", "test-pw")]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(dir.doc("dec.pdf").page_count(), 5);
}

#[cfg(feature = "rsa-signer")]
#[test]
fn signatures() {
    let dir = Dir::new("sign");
    let fixture = |f: &str| format!("{}/tests/fixtures/{f}", env!("CARGO_MANIFEST_DIR"));
    dir.ok(&[
        "sign",
        "five.pdf",
        "--key",
        &fixture("test-key.pem"),
        "--cert",
        &fixture("test-cert.pem"),
        "-o",
        "s.pdf",
    ]);
    assert!(dir.ok(&["verify", "s.pdf"]).contains("intact"));
    let path = dir.0.join("s.pdf");
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[9] ^= 1;
    std::fs::write(&path, bytes).unwrap();
    assert!(dir.fails(&["verify", "s.pdf"]).contains("BROKEN"));
    assert!(dir.fails(&["verify", "five.pdf"]).contains("no signatures"));
}

#[test]
fn editing_commands() {
    let dir = Dir::new("editing");
    dir.ok(&["replace", "five.pdf", "Page", "Sheet", "-o", "a.pdf"]);
    assert!(dir.ok(&["text", "a.pdf"]).starts_with("Sheet 1\n"));
    assert!(
        dir.fails(&["replace", "five.pdf", "Pgae", "x", "-o", "b.pdf"])
            .contains("not found")
    );
    dir.ok(&["crop", "five.pdf", "10,20,300,400", "-o", "c.pdf"]);
    assert_eq!(dir.doc("c.pdf").crop_box(5).unwrap().height(), 400.0);
    assert!(
        dir.ok(&["compress", "form.pdf", "-o", "s.pdf"])
            .contains("bytes")
    );

    std::fs::write(dir.0.join("note.txt"), "hello").unwrap();
    dir.ok(&["attach", "five.pdf", "note.txt", "-o", "d.pdf"]);
    assert!(
        dir.ok(&["attachments", "d.pdf"])
            .contains("note.txt (5 bytes)")
    );
}

#[test]
fn extracted_attachments_stay_in_the_directory() {
    let dir = Dir::new("attachments");
    let mut doc = dir.doc("five.pdf");
    for name in ["../../evil.txt", "C:\\x\\evil.txt", ".."] {
        let file = rustpdf::Attachment::new(name, name);
        doc.add_attachment(&file).unwrap();
    }
    doc.save(dir.0.join("evil.pdf")).unwrap();
    dir.ok(&["attachments", "evil.pdf", "-o", "out"]);
    let mut names: Vec<_> = std::fs::read_dir(dir.0.join("out"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["2-evil.txt", "attachment", "evil.txt"]);
}

#[test]
fn usage_errors() {
    let dir = Dir::new("usage");
    assert!(dir.fails(&[]).contains("USAGE"));
    assert!(dir.ok(&["--help"]).contains("USAGE"));
    assert!(dir.fails(&["frobnicate"]).contains("unknown command"));
    assert!(dir.fails(&["merge", "five.pdf"]).contains("missing `-o`"));
    assert!(
        dir.fails(&["info", "five.pdf", "--x"])
            .contains("unknown option")
    );
    assert!(dir.fails(&["info", "nope.pdf"]).contains("nope.pdf"));
}

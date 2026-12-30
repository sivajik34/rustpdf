//! Runs every feature over a folder of real PDFs and checks the results.
//!
//! ```sh
//! RUSTPDF_CORPUS=path/to/pdfs cargo test --release --test corpus -- --nocapture
//! ```
//!
//! Does nothing when `RUSTPDF_CORPUS` is not set. Files that cannot be opened
//! are counted, not failed: many collections contain broken files on purpose.
//! With `RUSTPDF_CORPUS_OUT` set, the edited files are written to that folder,
//! to check them with other software.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::Duration;

use rustpdf::{OptimizeOptions, PdfDocument, RedactionOptions, SearchOptions};

/// Longest time for one file.
const LIMIT: Duration = Duration::from_secs(60);
/// Text is compared on this many pages.
const PAGES: u32 = 5;

#[derive(Default)]
struct Outcome {
    opened: bool,
    redacted: bool,
    problems: Vec<String>,
}

fn texts(doc: &PdfDocument) -> Vec<Result<String, String>> {
    (1..=doc.page_count().min(PAGES))
        .map(|p| doc.page_text(p).map_err(|e| e.to_string()))
        .collect()
}

/// A word of plain letters from the first pages.
fn pick_word(texts: &[Result<String, String>]) -> Option<String> {
    texts
        .iter()
        .flatten()
        .flat_map(|t| t.split(|c: char| !c.is_alphabetic()))
        .find(|w| w.len() >= 5 && w.is_ascii())
        .map(str::to_owned)
}

fn check(path: &Path, out: Option<&Path>) -> Outcome {
    let mut result = Outcome::default();
    let bytes = std::fs::read(path).unwrap();
    let Ok(doc) = PdfDocument::from_bytes(&bytes) else {
        return result;
    };
    result.opened = true;
    // Objects that are missing from the file cannot be copied.
    let lo = doc.as_lopdf();
    let damaged = lo.catalog().is_err()
        || doc.page_count() == 0
        || lo
            .get_pages()
            .values()
            .any(|id| lo.get_dictionary(*id).is_err());
    if damaged {
        return result;
    }
    let before = texts(&doc);
    let word = pick_word(&before);
    let stem = path.file_stem().unwrap().to_string_lossy().into_owned();

    // Runs one feature on a copy, saves it, and opens the result again.
    let mut run = |name: &str,
                   edit: &dyn Fn(&mut PdfDocument) -> Result<Vec<u8>, String>,
                   verify: &dyn Fn(&PdfDocument) -> Result<(), String>| {
        let work = || {
            let bytes = edit(&mut doc.clone())?;
            if let Some(out) = out {
                std::fs::write(out.join(format!("{stem}.{name}.pdf")), &bytes).unwrap();
            }
            let back = PdfDocument::from_bytes(&bytes).map_err(|e| format!("reopen: {e}"))?;
            verify(&back)
        };
        let problem = match catch_unwind(AssertUnwindSafe(work)) {
            Ok(Ok(())) => return true,
            Ok(Err(e)) => e,
            Err(_) => "panicked".into(),
        };
        result.problems.push(format!("{name}: {problem}"));
        false
    };
    let text = |e: rustpdf::Error| e.to_string();
    let same_text = |d: &PdfDocument| {
        if d.page_count() != doc.page_count() {
            return Err(format!(
                "{} pages, not {}",
                d.page_count(),
                doc.page_count()
            ));
        }
        (texts(d) == before)
            .then_some(())
            .ok_or_else(|| "text changed".to_owned())
    };

    run("save", &|d| d.to_bytes().map_err(text), &same_text);
    run(
        "optimize",
        &|d| {
            d.to_bytes_optimized(&OptimizeOptions::default())
                .map_err(text)
        },
        &same_text,
    );
    run(
        "merge",
        &|d| {
            let mut merged = PdfDocument::merge([d.clone(), d.clone()]).map_err(text)?;
            merged.to_bytes().map_err(text)
        },
        &|d| {
            let pages = (d.page_count(), 2 * doc.page_count());
            (pages.0 == pages.1)
                .then_some(())
                .ok_or_else(|| format!("{pages:?} pages"))
        },
    );
    run(
        "read",
        &|d| {
            for page in 1..=d.page_count().min(PAGES) {
                d.page_images(page).map_err(text)?;
            }
            d.attachments();
            d.bookmarks();
            d.metadata();
            d.fields().map_err(text)?;
            d.to_bytes().map_err(text)
        },
        &|_| Ok(()),
    );
    if doc.has_form() {
        run(
            "flatten",
            &|d| {
                match d.flatten_form() {
                    // Reported on purpose instead of drawing question marks.
                    Err(e) if e.to_string().contains("fallback font") => {}
                    other => other.map_err(text)?,
                }
                d.to_bytes().map_err(text)
            },
            &|_| Ok(()),
        );
    }
    if let Some(word) = &word {
        let search = SearchOptions::default();
        let gone = |d: &PdfDocument| {
            let left = d.find_text(word, &search).map_err(text)?.len();
            (left == 0)
                .then_some(())
                .ok_or_else(|| format!("{left} x {word:?} left"))
        };
        let ok = run(
            "redact",
            &|d| {
                d.redact_text(word, &search, &RedactionOptions::default())
                    .map_err(text)?;
                d.to_bytes().map_err(text)
            },
            &gone,
        );
        run(
            "replace",
            &|d| {
                let r = d.replace_text(word, "Zq", &search).map_err(text)?;
                if r.replaced == 0 && r.skipped == 0 {
                    return Err("nothing replaced".into());
                }
                d.to_bytes().map_err(text)
            },
            &gone,
        );
        result.redacted = ok;
        if let Some(out) = out {
            std::fs::write(out.join(format!("{stem}.word")), word).unwrap();
        }
    }
    result
}

#[test]
fn corpus() {
    let Some(dir) = std::env::var_os("RUSTPDF_CORPUS") else {
        return;
    };
    let out = std::env::var_os("RUSTPDF_CORPUS_OUT").map(PathBuf::from);
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no PDF files found");
    // Expected panics are reported per file.
    let panics = Mutex::new(());
    std::panic::set_hook(Box::new(|info| {
        eprintln!("panic: {info}");
    }));

    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).max(1));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                while let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let (tx, rx) = mpsc::channel();
                    let (file, out) = (path.clone(), out.clone());
                    std::thread::spawn(move || {
                        let r = catch_unwind(AssertUnwindSafe(|| check(&file, out.as_deref())));
                        let _ = tx.send(r.unwrap_or_else(|_| Outcome {
                            problems: vec!["open: panicked".into()],
                            ..Outcome::default()
                        }));
                    });
                    let outcome = rx.recv_timeout(LIMIT).unwrap_or_else(|_| Outcome {
                        problems: vec![format!("no result within {LIMIT:?}")],
                        ..Outcome::default()
                    });
                    let _guard = panics.lock();
                    for p in &outcome.problems {
                        println!("{}: {p}", path.file_name().unwrap().to_string_lossy());
                    }
                    results.lock().unwrap().push(outcome);
                }
            });
        }
    });

    let results = results.into_inner().unwrap();
    let count = |f: &dyn Fn(&Outcome) -> bool| results.iter().filter(|r| f(r)).count();
    let failed = count(&|r| !r.problems.is_empty());
    println!(
        "{} files, {} opened, {} redacted, {failed} with problems",
        results.len(),
        count(&|r| r.opened),
        count(&|r| r.redacted),
    );
    assert_eq!(failed, 0, "some files had problems");
}

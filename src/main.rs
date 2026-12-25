//! The `rustpdf` command-line tool.

use std::io::Write;
use std::process::ExitCode;

use rustpdf::sign::verify_signatures;
use rustpdf::{
    EncryptOptions, FieldKind, FieldValue, Font, PdfDocument, RedactionOptions, SearchOptions,
    StampPosition, TextStamp,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const HELP: &str = "\
rustpdf - fill, redact, merge, stamp, protect and sign PDF files

USAGE:
  rustpdf info    <in.pdf>                     Page count, metadata, bookmarks, form fields
  rustpdf text    <in.pdf> [--pages 1,3-5]     Extract text
  rustpdf fill    <in.pdf> name=value... -o <out.pdf> [--flatten] [--font <file.ttf>]
  rustpdf flatten <in.pdf> -o <out.pdf>        Turn form fields into page content
  rustpdf redact  <in.pdf> <text>... -o <out.pdf> [--ignore-case] [--padding <points>]
                                               Remove text for good; also removes metadata.
                                               Use --padding 3 or so for scans, where the
                                               text layer may not match the picture exactly
  rustpdf merge   <in.pdf>... -o <out.pdf>
  rustpdf split   <in.pdf> -o <prefix> [--every <n>]
                                               Write <prefix>1.pdf, <prefix>2.pdf, ...
  rustpdf pages   <in.pdf> --pages 3,1-2 -o <out.pdf>
                                               Keep these pages, in this order
  rustpdf rotate  <in.pdf> <degrees> -o <out.pdf> [--pages ...]
  rustpdf stamp   <in.pdf> <text> -o <out.pdf> [--at <position>] [--pages ...] [--font <file.ttf>]
                                               {page} and {pages} are filled in. Positions:
                                               watermark (default), top-left, top, top-right,
                                               center, bottom-left, bottom, bottom-right
  rustpdf encrypt <in.pdf> -o <out.pdf>        Password from RUSTPDF_NEW_PASSWORD
  rustpdf decrypt <in.pdf> -o <out.pdf>
  rustpdf sign    <in.pdf> --key <key.pem> --cert <chain.pem> -o <out.pdf> [--reason <text>]
  rustpdf verify  <in.pdf>                     Check that signed content is unchanged

Set RUSTPDF_PASSWORD to open protected files. Passwords are not accepted as
arguments, because other users can see those. Use -- before text starting with a dash.
";

/// Parsed command line: positional arguments and options.
struct Args {
    positional: Vec<String>,
    options: Vec<(String, String)>,
}

const FLAGS: [&str; 2] = ["--flatten", "--ignore-case"];

impl Args {
    /// `allowed` lists the options of the command; anything else is an error.
    fn parse(args: &[String], allowed: &[&str]) -> Result<Args> {
        let mut out = Args {
            positional: Vec::new(),
            options: Vec::new(),
        };
        let mut it = args.iter();
        while let Some(a) = it.next() {
            if a == "--" {
                out.positional.extend(it.by_ref().cloned());
            } else if a.starts_with('-') && a.len() > 1 && a.parse::<f64>().is_err() {
                let name = if a == "--output" { "-o" } else { a.as_str() };
                if !allowed.contains(&name) {
                    return Err(format!("unknown option `{a}`").into());
                }
                let value = if FLAGS.contains(&name) {
                    String::new()
                } else {
                    it.next()
                        .ok_or_else(|| format!("`{a}` needs a value"))?
                        .clone()
                };
                out.options.push((name.to_string(), value));
            } else {
                out.positional.push(a.clone());
            }
        }
        Ok(out)
    }

    fn get(&self, name: &str) -> Option<&str> {
        let found = self.options.iter().rev().find(|(n, _)| n == name);
        found.map(|(_, v)| v.as_str())
    }

    fn require(&self, name: &str) -> Result<&str> {
        self.get(name)
            .ok_or_else(|| format!("missing `{name}`").into())
    }

    /// Exactly `N` positional arguments.
    fn exactly<const N: usize>(&self, what: &str) -> Result<[&str; N]> {
        let all: Vec<&str> = self.positional.iter().map(String::as_str).collect();
        all.try_into()
            .map_err(|_| format!("expected {what}").into())
    }

    /// The input file and at least one more argument.
    fn input_and_rest(&self, what: &str) -> Result<(&str, &[String])> {
        match self.positional.split_first() {
            Some((input, rest)) if !rest.is_empty() => Ok((input, rest)),
            _ => Err(format!("expected {what}").into()),
        }
    }

    /// The pages selected with `--pages`, or all.
    fn pages(&self, doc: &PdfDocument) -> Result<Vec<u32>> {
        match self.get("--pages") {
            Some(spec) => parse_pages(spec, doc.page_count()),
            None => Ok((1..=doc.page_count()).collect()),
        }
    }
}

/// Parse `1,3-5,8-` against a page count.
fn parse_pages(spec: &str, count: u32) -> Result<Vec<u32>> {
    let mut out = Vec::new();
    for part in spec.split(',').map(str::trim) {
        let bad = || format!("invalid page range `{part}`");
        let (from, to) = match part.split_once('-') {
            Some((a, "")) => (a.parse().map_err(|_| bad())?, count),
            Some((a, b)) => (a.parse().map_err(|_| bad())?, b.parse().map_err(|_| bad())?),
            None => {
                let page: u32 = part.parse().map_err(|_| bad())?;
                (page, page)
            }
        };
        if from == 0 || from > to || to > count {
            return Err(format!("{}: the document has {count} page(s)", bad()).into());
        }
        out.extend(from..=to);
    }
    Ok(out)
}

fn read(path: &str) -> Result<Vec<u8>> {
    std::fs::read(path).map_err(|e| format!("{path}: {e}").into())
}

fn open(path: &str) -> Result<PdfDocument> {
    let bytes = read(path)?;
    let doc = match std::env::var("RUSTPDF_PASSWORD") {
        // The password may be meant for another of several input files.
        Ok(pw) => PdfDocument::from_bytes(&bytes)
            .or_else(|_| PdfDocument::from_bytes_with_password(&bytes, &pw)),
        Err(_) => PdfDocument::from_bytes(&bytes),
    };
    doc.map_err(|e| match e {
        rustpdf::Error::Encrypted => {
            format!("{path}: the file is protected; set RUSTPDF_PASSWORD").into()
        }
        e => format!("{path}: {e}").into(),
    })
}

fn set_font(doc: &mut PdfDocument, args: &Args) -> Result<()> {
    if let Some(path) = args.get("--font") {
        let font = Font::open(path).map_err(|e| format!("{path}: {e}"))?;
        doc.set_fallback_font(Some(font));
    }
    Ok(())
}

fn save(doc: &mut PdfDocument, path: &str) -> Result<String> {
    write(path, &doc.to_bytes()?)
}

fn write(path: &str, bytes: &[u8]) -> Result<String> {
    std::fs::write(path, bytes).map_err(|e| format!("{path}: {e}"))?;
    Ok(format!("wrote {path}\n"))
}

fn info(path: &str) -> Result<String> {
    fn outline(out: &mut String, list: &[rustpdf::Bookmark], depth: usize) {
        for b in list {
            let page = b.page.map(|p| format!(" (page {p})")).unwrap_or_default();
            *out += &format!("{}{}{page}\n", "  ".repeat(depth), b.title);
            outline(out, &b.children, depth + 1);
        }
    }
    let doc = open(path)?;
    let mut out = format!("Pages: {}\n", doc.page_count());
    let m = doc.metadata();
    for (label, value) in [
        ("Title", m.title),
        ("Author", m.author),
        ("Subject", m.subject),
        ("Keywords", m.keywords),
        ("Creator", m.creator),
        ("Producer", m.producer),
    ] {
        if let Some(v) = value {
            out += &format!("{label}: {v}\n");
        }
    }
    let bookmarks = doc.bookmarks();
    if !bookmarks.is_empty() {
        out += "Bookmarks:\n";
        outline(&mut out, &bookmarks, 1);
    }
    let fields = doc.fields()?;
    if !fields.is_empty() {
        out += "Fields:\n";
    }
    for f in fields {
        let value = match f.value {
            Some(FieldValue::Text(t)) => t,
            Some(FieldValue::Bool(b)) => b.to_string(),
            Some(FieldValue::Many(v)) => v.join(","),
            None => String::new(),
        };
        out += &format!("  {} ({:?}) = {value}", f.name, f.kind);
        if !f.options.is_empty() {
            out += &format!("  options: {}", f.options.join(", "));
        }
        out += "\n";
    }
    Ok(out)
}

fn fill(args: &Args) -> Result<String> {
    let (input, pairs) = args.input_and_rest("an input file and name=value pairs")?;
    let output = args.require("-o")?;
    let mut doc = open(input)?;
    set_font(&mut doc, args)?;
    for pair in pairs {
        let (name, value) = pair
            .split_once('=')
            .ok_or_else(|| format!("expected name=value, got `{pair}`"))?;
        let value = if doc.field(name)?.kind == FieldKind::ListBox && value.contains(',') {
            FieldValue::Many(value.split(',').map(String::from).collect())
        } else {
            FieldValue::Text(value.into())
        };
        doc.set_field(name, value)?;
    }
    if args.get("--flatten").is_some() {
        doc.flatten_form()?;
    }
    save(&mut doc, output)
}

fn redact(args: &Args) -> Result<String> {
    let (input, needles) = args.input_and_rest("an input file and the text to redact")?;
    let output = args.require("-o")?;
    let mut doc = open(input)?;
    let search = SearchOptions {
        case_insensitive: args.get("--ignore-case").is_some(),
        ..Default::default()
    };
    let padding = match args.get("--padding") {
        Some(p) => p
            .parse()
            .ok()
            .filter(|p: &f64| p.is_finite() && *p >= 0.0)
            .ok_or("`--padding` needs a number of points")?,
        None => 0.0,
    };
    let opts = RedactionOptions {
        padding,
        ..Default::default()
    };
    // Search first, so that overlapping texts are all found.
    let mut matches = Vec::new();
    let mut out = String::new();
    for needle in needles {
        let found = doc.find_text(needle, &search)?;
        if found.is_empty() {
            return Err(format!("`{needle}` was not found; nothing was written").into());
        }
        out += &format!("`{needle}`: {} match(es)\n", found.len());
        matches.extend(found);
    }
    doc.redact_matches(&matches, &opts)?;
    doc.remove_metadata()?;
    out += &save(&mut doc, output)?;
    out += "Check the result: text inside scanned images, bookmarks and attachments is not searched.\n";
    Ok(out)
}

fn split(args: &Args) -> Result<String> {
    let [input] = args.exactly("one input file")?;
    let prefix = args.require("-o")?;
    let every: u32 = match args.get("--every") {
        Some(n) => n
            .parse()
            .ok()
            .filter(|n| *n > 0)
            .ok_or("`--every` needs a positive number")?,
        None => 1,
    };
    let mut out = String::new();
    for (i, mut part) in open(input)?.split_every(every)?.into_iter().enumerate() {
        out += &save(&mut part, &format!("{prefix}{}.pdf", i + 1))?;
    }
    Ok(out)
}

fn stamp(args: &Args) -> Result<String> {
    let [input, text] = args.exactly("an input file and the text")?;
    let output = args.require("-o")?;
    let position = match args.get("--at").unwrap_or("watermark") {
        "watermark" => None,
        "top-left" => Some(StampPosition::TopLeft),
        "top" => Some(StampPosition::TopCenter),
        "top-right" => Some(StampPosition::TopRight),
        "center" => Some(StampPosition::Center),
        "bottom-left" => Some(StampPosition::BottomLeft),
        "bottom" => Some(StampPosition::BottomCenter),
        "bottom-right" => Some(StampPosition::BottomRight),
        other => return Err(format!("unknown position `{other}`").into()),
    };
    let stamp = match position {
        Some(p) => TextStamp::new(text, p),
        None => TextStamp::watermark(text),
    };
    let mut doc = open(input)?;
    set_font(&mut doc, args)?;
    let pages = args.pages(&doc)?;
    doc.stamp_text(&pages, &stamp)?;
    save(&mut doc, output)
}

#[cfg(feature = "rsa-signer")]
fn sign(args: &Args) -> Result<String> {
    use rustpdf::sign::{RsaSigner, SignOptions, sign_pdf};
    let [input] = args.exactly("one input file")?;
    let output = args.require("-o")?;
    let text = |name| -> Result<String> { Ok(String::from_utf8(read(args.require(name)?)?)?) };
    let signer = RsaSigner::from_pem(&text("--key")?, &text("--cert")?)?;
    let opts = SignOptions {
        reason: args.get("--reason").map(String::from),
        ..Default::default()
    };
    write(output, &sign_pdf(&read(input)?, &signer, &opts)?)
}

#[cfg(not(feature = "rsa-signer"))]
fn sign(_: &Args) -> Result<String> {
    Err("this build has no signing support (feature `rsa-signer`)".into())
}

fn verify(args: &Args) -> Result<String> {
    let [input] = args.exactly("one input file")?;
    let signatures = verify_signatures(&read(input)?)?;
    if signatures.is_empty() {
        return Err("the file has no signatures".into());
    }
    let mut out = String::new();
    for s in &signatures {
        out += &format!(
            "{}: {}, signer {}{}\n",
            s.field_name,
            if s.is_intact() { "intact" } else { "BROKEN" },
            s.signer.as_deref().unwrap_or("unknown"),
            if s.covers_whole_document {
                ""
            } else {
                ", content was added after signing"
            }
        );
    }
    out += "Only integrity was checked, not whether the signer's certificate is trusted.\n";
    if signatures.iter().all(|s| s.is_intact()) {
        Ok(out)
    } else {
        Err(out.into())
    }
}

/// Run a command and return what to print.
fn run(command: &str, rest: &[String]) -> Result<String> {
    let parse = |allowed: &[&str]| Args::parse(rest, allowed);
    match command {
        "info" => info(parse(&[])?.exactly::<1>("one input file")?[0]),
        "text" => {
            let args = parse(&["--pages"])?;
            let [input] = args.exactly("one input file")?;
            let doc = open(input)?;
            let pages = args.pages(&doc)?;
            let texts: rustpdf::Result<Vec<String>> =
                pages.into_iter().map(|p| doc.page_text(p)).collect();
            Ok(texts?.join("\n\n") + "\n")
        }
        "fill" => fill(&parse(&["-o", "--flatten", "--font"])?),
        "flatten" => {
            let args = parse(&["-o"])?;
            let [input] = args.exactly("one input file")?;
            let output = args.require("-o")?;
            let mut doc = open(input)?;
            doc.flatten_form()?;
            save(&mut doc, output)
        }
        "redact" => redact(&parse(&["-o", "--ignore-case", "--padding"])?),
        "merge" => {
            let args = parse(&["-o"])?;
            let output = args.require("-o")?;
            let docs: Result<Vec<PdfDocument>> = args.positional.iter().map(|p| open(p)).collect();
            save(&mut PdfDocument::merge(docs?)?, output)
        }
        "split" => split(&parse(&["-o", "--every"])?),
        "pages" => {
            let args = parse(&["-o", "--pages"])?;
            let [input] = args.exactly("one input file")?;
            let (output, _) = (args.require("-o")?, args.require("--pages")?);
            let doc = open(input)?;
            save(&mut doc.extract_pages(&args.pages(&doc)?)?, output)
        }
        "rotate" => {
            let args = parse(&["-o", "--pages"])?;
            let [input, degrees] = args.exactly("an input file and the degrees")?;
            let output = args.require("-o")?;
            let degrees = degrees
                .parse()
                .map_err(|_| format!("invalid degrees `{degrees}`"))?;
            let mut doc = open(input)?;
            let pages = args.pages(&doc)?;
            doc.rotate_pages(&pages, degrees)?;
            save(&mut doc, output)
        }
        "stamp" => stamp(&parse(&["-o", "--at", "--pages", "--font"])?),
        "encrypt" => {
            let args = parse(&["-o"])?;
            let [input] = args.exactly("one input file")?;
            let output = args.require("-o")?;
            let password = std::env::var("RUSTPDF_NEW_PASSWORD")
                .ok()
                .filter(|p| !p.is_empty())
                .ok_or("set RUSTPDF_NEW_PASSWORD to the new password")?;
            write(
                output,
                &open(input)?.to_bytes_encrypted(&EncryptOptions::new(password))?,
            )
        }
        "decrypt" => {
            let args = parse(&["-o"])?;
            let [input] = args.exactly("one input file")?;
            let output = args.require("-o")?;
            save(&mut open(input)?, output)
        }
        "sign" => sign(&parse(&["-o", "--key", "--cert", "--reason"])?),
        "verify" => verify(&parse(&[])?),
        other => Err(format!("unknown command `{other}`; see `rustpdf help`").into()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.split_first() {
        None => Err(HELP.into()),
        Some((c, _)) if ["help", "--help", "-h"].contains(&c.as_str()) => Ok(HELP.into()),
        Some((c, _)) if ["--version", "-V"].contains(&c.as_str()) => {
            Ok(format!("rustpdf {}\n", env!("CARGO_PKG_VERSION")))
        }
        Some((command, rest)) => run(command, rest),
    };
    match result {
        Ok(out) => {
            // Ignore a closed pipe, as in `rustpdf text a.pdf | head`.
            let _ = std::io::stdout().write_all(out.as_bytes());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{}", format!("error: {e}").trim_end());
            ExitCode::FAILURE
        }
    }
}

//! Glyph names of the Adobe Glyph List that fonts for European languages use.

/// Names that are not built from a letter and an accent.
const NAMES: &str = "space  |nbspace  |exclam !|quotedbl \"|numbersign #|dollar $|percent %\
|ampersand &|quotesingle '|parenleft (|parenright )|asterisk *|plus +|comma ,|hyphen -|minus −\
|sfthyphen -|period .|slash /|zero 0|one 1|two 2|three 3|four 4|five 5|six 6|seven 7|eight 8\
|nine 9|colon :|semicolon ;|less <|equal =|greater >|question ?|at @|bracketleft [|backslash \\\
|bracketright ]|asciicircum ^|underscore _|grave `|braceleft {|braceright }|asciitilde ~\
|quoteleft ‘|quoteright ’|quotedblleft “|quotedblright ”|quotesinglbase ‚|quotedblbase „\
|guilsinglleft ‹|guilsinglright ›|guillemotleft «|guillemotright »|bullet •|endash –|emdash —\
|ellipsis …|Euro €|ff ff|fi fi|fl fl|ffi ffi|ffl ffl|exclamdown ¡|questiondown ¿|cent ¢\
|sterling £|currency ¤|yen ¥|brokenbar ¦|section §|dieresis ¨|copyright ©|ordfeminine ª\
|logicalnot ¬|registered ®|macron ¯|degree °|plusminus ±|onesuperior ¹|twosuperior ²\
|threesuperior ³|acute ´|mu µ|paragraph ¶|periodcentered ·|middot ·|cedilla ¸|ordmasculine º\
|onequarter ¼|onehalf ½|threequarters ¾|multiply ×|divide ÷|AE Æ|ae æ|OE Œ|oe œ|Oslash Ø\
|oslash ø|Eth Ð|eth ð|Thorn Þ|thorn þ|germandbls ß|Lslash Ł|lslash ł|Dcroat Đ|dcroat đ\
|Hbar Ħ|hbar ħ|dotlessi ı|dotlessj ȷ|Eng Ŋ|eng ŋ|Tbar Ŧ|tbar ŧ|florin ƒ|dagger †|daggerdbl ‡\
|perthousand ‰|trademark ™|fraction ⁄|circumflex ˆ|tilde ˜|caron ˇ|breve ˘|dotaccent ˙|ring ˚\
|ogonek ˛|hungarumlaut ˝|commaaccent ,|Scommaaccent Ș|scommaaccent ș|Tcommaaccent Ț\
|tcommaaccent ț|Gcommaaccent Ģ|gcommaaccent ģ|Kcommaaccent Ķ|kcommaaccent ķ|Lcommaaccent Ļ\
|lcommaaccent ļ|Ncommaaccent Ņ|ncommaaccent ņ|Rcommaaccent Ŗ|rcommaaccent ŗ|Alpha Α|Beta Β\
|Gamma Γ|Delta Δ|Epsilon Ε|Zeta Ζ|Eta Η|Theta Θ|Iota Ι|Kappa Κ|Lambda Λ|Mu Μ|Nu Ν|Xi Ξ\
|Omicron Ο|Pi Π|Rho Ρ|Sigma Σ|Tau Τ|Upsilon Υ|Phi Φ|Chi Χ|Psi Ψ|Omega Ω|alpha α|beta β\
|gamma γ|delta δ|epsilon ε|zeta ζ|eta η|theta θ|iota ι|kappa κ|lambda λ|nu ν|xi ξ|omicron ο\
|pi π|rho ρ|sigma σ|sigma1 ς|tau τ|upsilon υ|phi φ|chi χ|psi ψ|omega ω|infinity ∞\
|lessequal ≤|greaterequal ≥|notequal ≠|approxequal ≈|summation ∑|product ∏|radical √\
|integral ∫|partialdiff ∂|lozenge ◊|arrowleft ←|arrowright →|arrowup ↑|arrowdown ↓";

/// Letters with accents: accent name, then letter and accented letter in pairs.
const ACCENTED: &[(&str, &str)] = &[
    ("acute", "AÁEÉIÍOÓUÚYÝaáeéiíoóuúyýCĆcćLĹlĺNŃnńRŔrŕSŚsśZŹzź"),
    ("grave", "AÀEÈIÌOÒUÙaàeèiìoòuù"),
    (
        "circumflex",
        "AÂEÊIÎOÔUÛaâeêiîoôuûCĈcĉGĜgĝHĤhĥJĴjĵSŜsŝWŴwŵYŶyŷ",
    ),
    ("dieresis", "AÄEËIÏOÖUÜYŸaäeëiïoöuüyÿ"),
    ("tilde", "AÃNÑOÕaãnñoõIĨiĩUŨuũ"),
    ("ring", "AÅaåUŮuů"),
    ("caron", "CČcčDĎdďEĚeěLĽlľNŇnňRŘrřSŠsšTŤtťZŽzž"),
    ("cedilla", "CÇcçSŞsşTŢtţ"),
    ("ogonek", "AĄaąEĘeęIĮiįUŲuų"),
    ("macron", "AĀaāEĒeēIĪiīOŌoōUŪuū"),
    ("breve", "AĂaăEĔeĕGĞgğIĬiĭOŎoŏUŬuŭ"),
    ("dotaccent", "CĊcċEĖeėGĠgġIİZŻzż"),
    ("hungarumlaut", "OŐoőUŰuű"),
];

/// The text a glyph stands for, if the name says so.
pub(crate) fn text_of(name: &str) -> Option<String> {
    if name.chars().count() == 1 {
        return Some(name.to_owned());
    }
    let known = NAMES.split('|').find_map(|entry| {
        let (n, text) = entry.split_once(' ')?;
        (n == name).then_some(text)
    });
    if let Some(text) = known {
        return Some(text.to_owned());
    }
    let mut chars = name.chars();
    if let Some(letter) = chars.next()
        && let Some((_, pairs)) = ACCENTED.iter().find(|(a, _)| *a == chars.as_str())
    {
        let mut pairs = pairs.chars();
        while let (Some(plain), Some(accented)) = (pairs.next(), pairs.next()) {
            if plain == letter {
                return Some(accented.into());
            }
        }
    }
    if name == "bar" {
        return Some("|".into());
    }
    // `uni` and groups of four digits, or `u` and four to six digits.
    let hex = |h: &str| u32::from_str_radix(h, 16).ok().and_then(char::from_u32);
    let digits = |h: &str| h.bytes().all(|b| b.is_ascii_hexdigit());
    if let Some(h) = name.strip_prefix("uni")
        && digits(h)
        && !h.is_empty()
        && h.len() % 4 == 0
    {
        return (0..h.len()).step_by(4).map(|i| hex(&h[i..i + 4])).collect();
    }
    if let Some(h) = name.strip_prefix('u')
        && digits(h)
        && (4..=6).contains(&h.len())
    {
        return hex(h).map(String::from);
    }
    // Variants (`a.sc`) and ligatures (`f_f_i`).
    if let Some((base, _)) = name.split_once('.').filter(|(b, _)| !b.is_empty()) {
        return text_of(base);
    }
    if name.contains('_') {
        return name.split('_').map(text_of).collect();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::text_of;

    #[test]
    fn names() {
        for (name, text) in [
            ("A", "A"),
            ("space", " "),
            ("eacute", "é"),
            ("Scaron", "Š"),
            ("germandbls", "ß"),
            ("bar", "|"),
            ("ffi", "ffi"),
            ("uni4E1A", "业"),
            ("uni00660069", "fi"),
            ("u1F600", "😀"),
            ("a.sc", "a"),
            ("T_h", "Th"),
            ("Omega", "Ω"),
        ] {
            assert_eq!(text_of(name).as_deref(), Some(text), "{name}");
        }
        for name in ["g123", "", ".notdef", "union", "cid_"] {
            assert_eq!(text_of(name), None, "{name}");
        }
    }
}

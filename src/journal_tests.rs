use super::{Escaping, tail};
use std::io::{self, Write};

/// `chunks` written one after another through an escaping writer, then finished.
fn shown(chunks: &[&[u8]]) -> io::Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut escaping = Escaping::new(&mut output);
    chunks
        .iter()
        .try_for_each(|chunk| escaping.write_all(chunk))?;
    escaping.finish()?;
    Ok(output)
}

#[test]
fn control_characters_are_shown_escaped() -> io::Result<()> {
    assert_eq!(shown(&[b"plain\ttext\n"])?, b"plain\ttext\n");
    assert_eq!(
        shown(&[b"\x1b[2Jgone\r\x07\x7f"])?,
        b"\\x1b[2Jgone\\x0d\\x07\\x7f"
    );
    // U+009B, the one-character CSI, in UTF-8; U+00E9 passes.
    assert_eq!(
        shown(&[b"\xc2\x9b31m \xc3\xa9 \xc2\xa9"])?,
        b"\\xc2\\x9b31m \xc3\xa9 \xc2\xa9"
    );
    // A bare C1 byte is not UTF-8; continuation bytes inside a character pass.
    assert_eq!(shown(&[b"a\x9bb \xe2\x82\xac"])?, b"a\\x9bb \xe2\x82\xac");
    assert_eq!(shown(&[b"\xff\xc3("])?, b"\\xff\\xc3(");
    // Split across writes, as a follow reads it.
    assert_eq!(shown(&[b"a\xc2", b"\x9bb"])?, b"a\\xc2\\x9bb");
    assert_eq!(shown(&[b"\xe2", b"\x82", b"\xac!"])?, b"\xe2\x82\xac!");
    assert_eq!(shown(&[b"a\xc2", b"\xc2", b"\x85"])?, b"a\\xc2\\xc2\\x85");
    // A character the log ends inside of is not UTF-8.
    assert_eq!(shown(&[b"end\xe2\x82"])?, b"end\\xe2\\x82");
    Ok(())
}

fn tailed(text: &str, count: usize) -> io::Result<String> {
    let mut output = Vec::new();
    tail(&mut text.as_bytes(), count, &mut output)?;
    String::from_utf8(output).map_err(io::Error::other)
}

#[test]
fn tail_keeps_the_last_lines_asked_for() -> io::Result<()> {
    let text = "one\ntwo\nthree\nfour\n";
    assert_eq!(tailed(text, 2)?, "three\nfour\n");
    assert_eq!(tailed(text, 4)?, text);
    assert_eq!(tailed(text, 9)?, text);
    assert_eq!(tailed(text, 0)?, "");
    // A last line cut short of its newline is still a line.
    assert_eq!(tailed("one\ntwo", 1)?, "two");
    assert_eq!(tailed("", 3)?, "");
    Ok(())
}

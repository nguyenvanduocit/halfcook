#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use cove_term::{
    ClientQueue, Frame, Key, MAX_PENDING, Modes, Mods, Push, Screen, decode, encode, encode_key,
    encode_paste, snapshot,
};

const FIXTURE: &str = concat!(
    "main one\r\nmain two\r\n",
    "\x1b[1;34mdir\x1b[0m  \x1b[32mfile.rs\x1b[0m  \x1b[48;5;236;38;2;255;128;0morange\x1b[0m\r\n",
    "$ vim\r\n",
    "\x1b[?2004h\x1b[?1049h\x1b[2J\x1b[H",
    "\x1b[7m NORMAL \x1b[0m\x1b[5;10Hhello \x1b[3mitalic\x1b[0m",
    "\x1b[10;1H~\x1b[11;1H~ wide \u{4e2d}\u{6587}\x1b[3;7H",
);

fn assert_same(a: &Screen, b: &Screen) {
    let (ga, gb) = (a.cells(), b.cells());
    assert_eq!((ga.cols(), ga.rows()), (gb.cols(), gb.rows()));
    for r in 0..ga.rows() {
        assert_eq!(ga.row(r), gb.row(r), "row {r}");
    }
    assert_eq!(ga.cursor(), gb.cursor());
    assert_eq!(a.modes(), b.modes());
}

#[test]
fn snapshot_replays_a_tab_as_the_cell_it_occupies() {
    let mut screen = Screen::new(80, 24, 100);
    screen.feed(b"a\tb\r\n");
    let mut fresh = Screen::new(80, 24, 100);
    fresh.feed(&snapshot(&screen));
    for s in [&screen, &fresh] {
        assert_eq!(s.cells().cell(0, 8).unwrap().ch, 'b');
        assert_eq!(s.cells().cell(0, 1).unwrap().ch, ' ');
    }
    assert_same(&screen, &fresh);
}

#[test]
fn snapshot_reproduces_the_grid() {
    let mut screen = Screen::new(80, 24, 1000);
    for n in 0..40 {
        screen.feed(format!("history {n}\r\n").as_bytes());
    }
    screen.feed(FIXTURE.as_bytes());
    let mut fresh = Screen::new(80, 24, 1000);
    fresh.feed(&snapshot(&screen));
    assert_same(&screen, &fresh);
    assert!(screen.modes().alt_screen && screen.modes().bracketed_paste);

    // Leaving the alternate screen brings the main screen back, scrollback included.
    screen.feed(b"\x1b[?1049l");
    fresh.feed(b"\x1b[?1049l");
    assert_same(&screen, &fresh);
    let text = |s: &Screen| {
        (0..24)
            .map(|r| s.cells().row(r).iter().map(|c| c.ch).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert!(text(&fresh).contains("main two"));
    fresh.scroll(1000);
    assert!(text(&fresh).contains("history 0"));

    // Every way of entering the alternate screen keeps the main screen in the snapshot.
    for enter in [
        "\x1b[?1049;1h",
        "\x1b[?25;1049h",
        "\x1b[?1;1049h",
        "\x1b[?47h",
    ] {
        let mut live = Screen::new(20, 6, 100);
        live.feed(b"main text\r\n");
        live.feed(enter.as_bytes());
        live.feed(b"alt text");
        let mut replay = Screen::new(20, 6, 100);
        replay.feed(&snapshot(&live));
        replay.feed(b"\x1b[?1049l");
        assert!(text(&replay).contains("main text"), "{enter:?}");
    }

    // Taking a snapshot leaves the live screen alone, whatever region or origin mode is set.
    for setup in ["\x1b[1;5r", "\x1b[3;8r\x1b[?6h\x1b[2;3H"] {
        let mut live = Screen::new(20, 10, 100);
        live.feed(b"\x1b[?1049h");
        for n in 1..=10 {
            live.feed(format!("row{n}\r\n").as_bytes());
        }
        live.feed(setup.as_bytes());
        let before: Vec<_> = (0..10).map(|r| live.cells().row(r)).collect();
        let cursor = live.cells().cursor();
        let _ = snapshot(&live);
        let after: Vec<_> = (0..10).map(|r| live.cells().row(r)).collect();
        assert_eq!(
            (before, cursor),
            (after, live.cells().cursor()),
            "{setup:?}"
        );
    }
}

/// A program that scrolls part of the screen (tmux above its status line, vim, less) keeps doing so after a
/// reattach: the snapshot carries the scroll region and origin mode, and the cursor stays where it was.
#[test]
fn snapshot_keeps_the_scroll_region_and_origin_mode() {
    let lines = |s: &Screen| -> Vec<String> {
        (0..s.cells().rows())
            .map(|r| s.cells().row(r).iter().map(|c| c.ch).collect::<String>().trim_end().to_owned())
            .collect()
    };
    for (setup, then) in [
        // A status line below a region of five rows.
        ("\x1b[6;1HSTATUS\x1b[1;5ra\r\nb\r\nc\r\nd\r\ne", "\r\nf"),
        // Origin mode: the cursor's row counts from the region's top.
        ("\x1b[1;1HTOP\x1b[2;5r\x1b[?6h\x1b[2;3Hx", "\x1b[1;1Hy\r\n\n\n\nz"),
    ] {
        let mut live = Screen::new(20, 6, 100);
        live.feed(setup.as_bytes());
        let mut fresh = Screen::new(20, 6, 100);
        fresh.feed(&snapshot(&live));
        assert_same(&live, &fresh);
        live.feed(then.as_bytes());
        fresh.feed(then.as_bytes());
        assert_eq!(lines(&live), lines(&fresh), "{setup:?}");
        assert_same(&live, &fresh);
    }
}

#[test]
fn query_answered_once() {
    let mut screen = Screen::new(80, 24, 100);
    screen.feed(b"\x1b[6n");
    assert_eq!(screen.take_replies(), b"\x1b[1;1R");
    assert!(screen.take_replies().is_empty());
}

#[test]
fn frames_round_trip() {
    let frames = [
        Frame::SnapshotBegin {
            seq: 7,
            cols: 80,
            rows: 24,
        },
        Frame::SnapshotChunk(vec![1, 2, 3]),
        Frame::SnapshotEnd,
        Frame::Output {
            seq: u64::MAX,
            bytes: b"out".to_vec(),
        },
        Frame::Exit { code: Some(-1) },
        Frame::Exit { code: None },
        Frame::Input(b"in".to_vec()),
        Frame::Resize { cols: 132, rows: 43 },
    ];
    for f in frames {
        let bytes = encode(&f);
        assert_eq!(decode(&bytes).unwrap(), f);
    }
    let begin = encode(&Frame::SnapshotBegin {
        seq: 7,
        cols: 80,
        rows: 24,
    });
    assert!(decode(&begin[..begin.len() - 1]).is_err());
}

#[test]
fn queue_overflows_past_one_mib() {
    let mut q = ClientQueue::default();
    assert_eq!(q.push(MAX_PENDING - 1), Push::Queued);
    assert_eq!(q.push(1), Push::Queued);
    assert_eq!(q.push(1), Push::Overflow);
}

#[test]
fn key_encoding_follows_modes() {
    let plain = Modes::default();
    let app = Modes {
        app_cursor: true,
        bracketed_paste: true,
        ..Modes::default()
    };
    assert_eq!(encode_key(Key::Up, Mods::default(), &plain), b"\x1b[A");
    assert_eq!(encode_key(Key::Up, Mods::default(), &app), b"\x1bOA");
    assert_eq!(encode_paste("a", &app), b"\x1b[200~a\x1b[201~");
    let crafted = encode_paste("\x1b[2\x1b[201~01~", &app);
    assert_eq!(crafted.windows(6).filter(|w| *w == b"\x1b[201~").count(), 1);
    assert!(crafted.ends_with(b"\x1b[201~"));
}

#[test]
fn binary_output_does_not_panic() {
    let mut screen = Screen::new(80, 24, 100);
    let noise: Vec<u8> = (0..=255u8).cycle().take(1024 * 1024).collect();
    screen.feed(&noise);
    screen.feed(b"\x1bc");
    let g = screen.cells();
    for r in 0..g.rows() {
        assert!(g.row(r).iter().all(|c| c.ch == ' '), "row {r}");
    }
}

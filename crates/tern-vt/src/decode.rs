//! Turning the byte stream into characters, controls and sequences. The
//! decoder only recognizes the structure; `Sink` (the terminal) gives each
//! piece its meaning.

/// At most this many numbers per control sequence.
const PARAM_SLOTS: usize = 32;
/// At most this many intermediate bytes, the private marker included.
const INTERMEDIATE_LIMIT: usize = 4;
/// At most this many OSC parameters are kept.
const OSC_FIELD_LIMIT: usize = 520;
/// OSC strings longer than this are discarded.
const MAX_OSC_BYTES: usize = 8 << 20;
/// An OSC buffer larger than this is given back after use.
const OSC_KEEP_BYTES: usize = 4096;

const REPLACEMENT: char = '\u{fffd}';

/// What the decoder hands over.
pub(crate) trait Sink {
    /// Printable ASCII (0x20-0x7E), in ground state.
    fn print_ascii(&mut self, run: &[u8]);
    /// Consecutive printable-ASCII lines each followed by CR LF, starting
    /// with a line of `first_len` bytes; returns how many bytes of `bytes`
    /// were taken (0 to leave them to `print_ascii` and `newlines`).
    fn print_ascii_lines(&mut self, bytes: &[u8], first_len: usize) -> usize {
        let _ = (bytes, first_len);
        0
    }
    /// Any other characters handed to printing, in order: decoded UTF-8,
    /// U+FFFD for invalid input, and DEL.
    fn print_chars(&mut self, chars: &[char]);
    /// A C0 control to execute.
    fn control(&mut self, byte: u8);
    /// `count` pairs of CR LF in a row, in ground state: the same as
    /// handing over CR and then LF, `count` times.
    fn newlines(&mut self, count: usize) {
        for _ in 0..count {
            self.control(b'\r');
            self.control(b'\n');
        }
    }
    /// `ESC intermediates final`.
    fn escape(&mut self, intermediates: &[u8], fin: u8);
    fn csi(&mut self, csi: &Csi<'_>);
    /// An OSC string; `bell` tells whether it ended with BEL.
    fn osc(&mut self, osc: &Osc<'_>, bell: bool);
    /// Whether to stop right after the control or escape sequence just
    /// handed over.
    fn stop_here(&self) -> bool;
}

/// The states other than ground (which is `None` in `Decoder::state`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Escape,
    EscapeIntermediate,
    CsiEntry,
    CsiParam,
    CsiIntermediate,
    CsiIgnore,
    DcsEntry,
    DcsParam,
    DcsIntermediate,
    DcsPassthrough,
    DcsIgnore,
    OscString,
    SosString,
}

/// The numbers of a control sequence, grouped into parameters.
#[derive(Clone, Debug)]
pub(crate) struct Params {
    nums: [u16; PARAM_SLOTS],
    len: usize,
    /// Bit k is set when number k follows a `:` (a sub-parameter).
    sub: u32,
    /// The number in progress, and whether one is (a parameter byte came).
    current: u32,
    open: bool,
    overflow: bool,
    /// Worked out by `end`: `starts[i]` is the index in `nums` of parameter
    /// i's first number, `starts[groups]` the end.
    starts: [u8; PARAM_SLOTS + 1],
    groups: usize,
}

impl Default for Params {
    fn default() -> Params {
        Params {
            nums: [0; PARAM_SLOTS],
            len: 0,
            sub: 0,
            current: 0,
            open: false,
            overflow: false,
            starts: [0; PARAM_SLOTS + 1],
            groups: 0,
        }
    }
}

/// A number with one more digit, saturating at 65535.
#[inline]
fn add_digit(n: u32, d: u8) -> u32 {
    (n * 10 + (d - b'0') as u32).min(u16::MAX as u32)
}

impl Params {
    fn clear(&mut self) {
        self.len = 0;
        self.sub = 0;
        self.current = 0;
        self.open = false;
        self.overflow = false;
    }

    fn digit(&mut self, d: u8) {
        self.open = true;
        self.current = add_digit(self.current, d);
    }

    /// Ends the number in progress (`;` or `:`); the next is a sub-parameter
    /// after `:`.
    fn separator(&mut self, colon: bool) {
        self.store(self.current, colon);
        self.current = 0;
        self.open = true;
    }

    /// Stores a finished number; at most `PARAM_SLOTS` fit.
    #[inline]
    fn store(&mut self, n: u32, colon: bool) {
        if self.len == PARAM_SLOTS {
            self.overflow = true;
            return;
        }
        self.nums[self.len] = n as u16;
        self.len += 1;
        if colon && self.len < PARAM_SLOTS {
            self.sub |= 1 << self.len;
        }
    }

    /// Closes the sequence's parameters at its final byte and groups them
    /// (without sub-parameters, parameter i is number i).
    fn end(&mut self) {
        if self.open {
            self.store(self.current, false);
        }
        if self.sub == 0 {
            self.groups = self.len;
            return;
        }
        let mut groups = 0;
        for k in 0..self.len {
            if self.sub & (1 << k) == 0 {
                self.starts[groups] = k as u8;
                groups += 1;
            }
        }
        self.starts[groups] = self.len as u8;
        self.groups = groups;
    }

    /// The number of parameters.
    #[inline]
    pub(crate) fn count(&self) -> usize {
        self.groups
    }

    /// Parameter `i`: its first number and its sub-parameters.
    #[inline]
    pub(crate) fn group(&self, i: usize) -> &[u16] {
        if i >= self.groups {
            return &[];
        }
        if self.sub == 0 {
            return &self.nums[i..=i];
        }
        &self.nums[self.starts[i] as usize..self.starts[i + 1] as usize]
    }

    /// The first number of parameter `i` (0 when it is missing).
    #[inline]
    pub(crate) fn get(&self, i: usize) -> u16 {
        self.group(i).first().copied().unwrap_or(0)
    }

    /// The first number of parameter `i`, or `default` when it is missing
    /// or 0 (ECMA-48's "Pn, default d").
    #[inline]
    pub(crate) fn or(&self, i: usize, default: u16) -> u16 {
        match self.get(i) {
            0 => default,
            n => n,
        }
    }
}

/// A control sequence: `CSI` parameters intermediates final.
pub(crate) struct Csi<'a> {
    pub(crate) params: &'a Params,
    /// The private marker (if any) followed by the intermediate bytes.
    pub(crate) inter: &'a [u8],
    pub(crate) fin: u8,
}

/// An OSC string's parameters (raw bytes, separated at `;`).
pub(crate) struct Osc<'a> {
    data: &'a [u8],
    ends: &'a [u32],
}

impl<'a> Osc<'a> {
    pub(crate) fn len(&self) -> usize {
        self.ends.len()
    }

    pub(crate) fn get(&self, i: usize) -> Option<&'a [u8]> {
        let end = *self.ends.get(i)? as usize;
        let start = if i == 0 { 0 } else { self.ends[i - 1] as usize };
        Some(&self.data[start..end])
    }

    /// Parameters `from..`, as bytes.
    pub(crate) fn from(&self, from: usize) -> impl Iterator<Item = &'a [u8]> + '_ {
        (from..self.len()).filter_map(|i| self.get(i))
    }
}

/// The OSC string being collected.
#[derive(Default)]
struct OscBuf {
    data: Vec<u8>,
    ends: Vec<u32>,
    lost: bool,
    too_long: bool,
}

impl OscBuf {
    fn clear(&mut self) {
        self.data.clear();
        self.ends.clear();
        self.lost = false;
        self.too_long = false;
    }

    fn byte(&mut self, b: u8) {
        if self.lost || self.too_long {
            return;
        }
        if self.ends.is_empty() {
            self.ends.push(0);
        }
        if self.data.len() == MAX_OSC_BYTES {
            self.too_long = true;
            self.data = Vec::new();
            return;
        }
        self.data.push(b);
        if let Some(end) = self.ends.last_mut() {
            *end = self.data.len() as u32;
        }
    }

    fn separator(&mut self) {
        if self.lost || self.too_long {
            return;
        }
        if self.ends.is_empty() {
            self.ends.push(0);
        }
        if self.ends.len() == OSC_FIELD_LIMIT {
            self.lost = true;
        } else {
            self.ends.push(self.data.len() as u32);
        }
    }

    fn release(&mut self) {
        if self.data.capacity() > OSC_KEEP_BYTES {
            self.data = Vec::with_capacity(OSC_KEEP_BYTES);
        }
    }
}

/// How many decoded characters are handed over at a time.
const BATCH: usize = 64;

/// A UTF-8 character being assembled across bytes (and pieces).
#[derive(Clone, Copy, Default)]
struct Utf8 {
    code: u32,
    need: u8,
    lo: u8,
    hi: u8,
}

impl Utf8 {
    /// Takes one byte of UTF-8 in ground state; returns whether it was used
    /// (an unexpected byte ends the sequence and is read again afresh).
    fn byte<S: Sink>(&mut self, sink: &mut S, b: u8) -> bool {
        let u = self;
        if u.need == 0 {
            let (need, lo, hi, bits) = match b {
                0x80..=0x9f => return true,
                0xc2..=0xdf => (1, 0x80, 0xbf, b & 0x1f),
                0xe0 => (2, 0xa0, 0xbf, b & 0x0f),
                0xe1..=0xec | 0xee | 0xef => (2, 0x80, 0xbf, b & 0x0f),
                0xed => (2, 0x80, 0x9f, b & 0x0f),
                0xf0 => (3, 0x90, 0xbf, b & 0x07),
                0xf1..=0xf3 => (3, 0x80, 0xbf, b & 0x07),
                0xf4 => (3, 0x80, 0x8f, b & 0x07),
                0x00..=0x7f => return false,
                _ => {
                    sink.print_chars(&[REPLACEMENT]);
                    return true;
                }
            };
            *u = Utf8 {
                code: bits as u32,
                need,
                lo,
                hi,
            };
            return true;
        }
        if b < u.lo || b > u.hi {
            *u = Utf8::default();
            sink.print_chars(&[REPLACEMENT]);
            return false;
        }
        u.code = u.code << 6 | (b & 0x3f) as u32;
        u.need -= 1;
        u.lo = 0x80;
        u.hi = 0xbf;
        if u.need == 0 {
            let ch = char::from_u32(u.code).unwrap_or(REPLACEMENT);
            *u = Utf8::default();
            if !is_c1(ch) {
                sink.print_chars(&[ch]);
            }
        }
        true
    }
}

pub(crate) struct Decoder {
    /// `None` in ground state.
    state: Option<State>,
    utf8: Utf8,
    params: Params,
    inter: [u8; INTERMEDIATE_LIMIT],
    inter_len: usize,
    inter_overflow: bool,
    osc: OscBuf,
    /// Decoded characters waiting to be handed over (`text_run`).
    batch: [char; BATCH],
}

impl Default for Decoder {
    fn default() -> Decoder {
        Decoder {
            state: None,
            utf8: Utf8::default(),
            params: Params::default(),
            inter: [0; INTERMEDIATE_LIMIT],
            inter_len: 0,
            inter_overflow: false,
            osc: OscBuf::default(),
            batch: ['\0'; BATCH],
        }
    }
}

#[inline]
fn allow_fast_paths() -> bool {
    #[cfg(test)]
    if crate::test_support::slow_paths() {
        return false;
    }
    true
}

/// How many CR LF pairs follow one another from `from`, to be handed over
/// at once (none on the slow paths tests compare with).
fn crlf_pairs(bytes: &[u8], from: usize) -> usize {
    if !allow_fast_paths() {
        return 0;
    }
    let mut i = from;
    while i + 1 < bytes.len() && bytes[i] == b'\r' && bytes[i + 1] == b'\n' {
        i += 2;
    }
    (i - from) / 2
}

/// The end of the run of printable ASCII starting at `from` (which is
/// printable). Short runs are common between sequences, so the first bytes
/// are looked at one by one before whole blocks.
#[inline]
pub(crate) fn ascii_run_end(bytes: &[u8], from: usize) -> usize {
    const LANES: usize = 16;
    let printable = |b: u8| (0x20..0x7f).contains(&b);
    let mut i = from + 1;
    let first = bytes.len().min(from + 8);
    while i < first {
        if !printable(bytes[i]) {
            return i;
        }
        i += 1;
    }
    while i + LANES <= bytes.len() {
        let chunk: &[u8; LANES] = bytes[i..i + LANES].try_into().unwrap_or(&[0; LANES]);
        let mut bad = false;
        for &b in chunk {
            bad |= !(0x20..0x7f).contains(&b);
        }
        if bad {
            break;
        }
        i += LANES;
    }
    while i < bytes.len() && (0x20..0x7f).contains(&bytes[i]) {
        i += 1;
    }
    i
}

/// Decodes the UTF-8 character at the start of `b` (whose first byte is
/// above ASCII) if it is whole and valid: the character and its length.
/// Valid means the continuation bytes are 0x80-0xBF and the code point is
/// neither overlong, a surrogate nor above U+10FFFF, which is exactly the
/// set the per-byte ranges of `utf8_byte` accept.
#[inline]
fn decode_utf8(b: &[u8]) -> Option<(char, usize)> {
    let b0 = b[0] as u32;
    let cont = |i: usize| match b.get(i) {
        Some(&c) if c & 0xc0 == 0x80 => Some((c & 0x3f) as u32),
        _ => None,
    };
    let (code, len) = if b0 < 0xe0 {
        if b0 < 0xc2 {
            return None;
        }
        ((b0 & 0x1f) << 6 | cont(1)?, 2)
    } else if b0 < 0xf0 {
        let code = (b0 & 0x0f) << 12 | cont(1)? << 6 | cont(2)?;
        if code < 0x800 {
            return None;
        }
        (code, 3)
    } else {
        if b0 > 0xf4 {
            return None;
        }
        let code = (b0 & 0x07) << 18 | cont(1)? << 12 | cont(2)? << 6 | cont(3)?;
        if code < 0x10000 {
            return None;
        }
        (code, 4)
    };
    Some((char::from_u32(code)?, len))
}

/// Decoded C1 controls are dropped.
fn is_c1(ch: char) -> bool {
    ('\u{80}'..='\u{9f}').contains(&ch)
}

impl Decoder {
    /// Interprets `bytes`; returns how many were taken (all of them, unless
    /// the sink asked to stop after a control sequence).
    pub(crate) fn feed<S: Sink>(&mut self, sink: &mut S, bytes: &[u8]) -> usize {
        let mut i = 0;
        while i < bytes.len() {
            if let Some(state) = self.state {
                let b = bytes[i];
                i += 1;
                if self.step(sink, state, b) {
                    return i;
                }
                continue;
            }
            if self.utf8.need > 0 {
                if self.utf8.byte(sink, bytes[i]) {
                    i += 1;
                }
                continue;
            }
            let b = bytes[i];
            match b {
                0x20..=0x7e => {
                    let end = ascii_run_end(bytes, i);
                    if allow_fast_paths()
                        && let Some(&[b'\r', b'\n', next]) = bytes.get(end..end + 3)
                        && (0x20..=0x7e).contains(&next)
                    {
                        let taken = sink.print_ascii_lines(&bytes[i..], end - i);
                        if taken > 0 {
                            i += taken;
                            continue;
                        }
                    }
                    sink.print_ascii(&bytes[i..end]);
                    i = end;
                    let pairs = crlf_pairs(bytes, i);
                    if pairs > 0 {
                        sink.newlines(pairs);
                        i += 2 * pairs;
                    }
                }
                0x80.. => i = self.text_run(sink, bytes, i),
                0x1b => match self.whole_csi(sink, &bytes[i..]) {
                    Some((len, stop)) => {
                        i += len;
                        if stop {
                            return i;
                        }
                    }
                    None => {
                        self.enter_escape();
                        i += 1;
                    }
                },
                0x7f => {
                    sink.print_chars(&['\x7f']);
                    i += 1;
                }
                b'\r' => match crlf_pairs(bytes, i) {
                    0 => {
                        sink.control(b);
                        i += 1;
                    }
                    pairs => {
                        sink.newlines(pairs);
                        i += 2 * pairs;
                    }
                },
                _ => {
                    sink.control(b);
                    i += 1;
                }
            }
        }
        i
    }

    /// Decodes text from `from` (whose byte is above ASCII) up to the next
    /// control, ESC or DEL, handing it over in batches of characters (the
    /// printable ASCII among them included); returns where it stopped.
    fn text_run<S: Sink>(&mut self, sink: &mut S, bytes: &[u8], from: usize) -> usize {
        let (batch, utf8) = (&mut self.batch, &mut self.utf8);
        let mut n = 0;
        let mut i = from;
        while i < bytes.len() {
            let b = bytes[i];
            if b < 0x80 {
                if !(0x20..0x7f).contains(&b) {
                    break;
                }
                batch[n] = b as char;
                n += 1;
                if n == BATCH {
                    sink.print_chars(batch);
                    n = 0;
                }
                i += 1;
                continue;
            }
            if let Some((ch, len)) = decode_utf8(&bytes[i..]) {
                if !is_c1(ch) {
                    batch[n] = ch;
                    n += 1;
                    if n == BATCH {
                        sink.print_chars(batch);
                        n = 0;
                    }
                }
                i += len;
                continue;
            }
            if n > 0 {
                sink.print_chars(&batch[..n]);
                n = 0;
            }
            // An invalid or unfinished sequence: byte by byte until a
            // character boundary, so that maximal subparts are found exactly.
            loop {
                if !utf8.byte(sink, bytes[i]) {
                    return i;
                }
                i += 1;
                if utf8.need == 0 || i >= bytes.len() {
                    break;
                }
            }
        }
        if n > 0 {
            sink.print_chars(&batch[..n]);
        }
        i
    }

    /// A shortcut for the commonest case: a whole control sequence of the
    /// plain form `ESC [ marker? (digit | ; | :)* intermediate* final` lying
    /// in `bytes`. It collects the parameters with the same steps as the
    /// byte-by-byte states and hands the sequence over the same way; for
    /// anything else (a sequence cut short, controls inside it, an ignored
    /// form) it returns `None` having taken nothing, and the byte-by-byte
    /// states read it. Returns the sequence's length and whether to stop.
    fn whole_csi<S: Sink>(&mut self, sink: &mut S, bytes: &[u8]) -> Option<(usize, bool)> {
        #[cfg(test)]
        if crate::test_support::slow_paths() {
            return None;
        }
        if bytes.get(1) != Some(&b'[') {
            return None;
        }
        self.params.clear();
        self.inter_len = 0;
        self.inter_overflow = false;
        let mut i = 2;
        if let Some(&m @ b'<'..=b'?') = bytes.get(i) {
            self.collect(m);
            i += 1;
        }
        let (mut n, mut open) = (0u32, false);
        loop {
            match *bytes.get(i)? {
                d @ b'0'..=b'9' => {
                    n = add_digit(n, d);
                    open = true;
                }
                sep @ (b';' | b':') => {
                    self.params.store(n, sep == b':');
                    (n, open) = (0, true);
                }
                _ => break,
            }
            i += 1;
        }
        self.params.current = n;
        self.params.open = open;
        while let b @ 0x20..=0x2f = *bytes.get(i)? {
            self.collect(b);
            i += 1;
        }
        match *bytes.get(i)? {
            fin @ 0x40..=0x7e => Some((i + 1, self.dispatch_csi(sink, fin))),
            _ => None,
        }
    }

    fn enter_escape(&mut self) {
        self.state = Some(State::Escape);
        self.inter_len = 0;
        self.inter_overflow = false;
    }

    fn collect(&mut self, b: u8) {
        if self.inter_len == INTERMEDIATE_LIMIT {
            self.inter_overflow = true;
        } else {
            self.inter[self.inter_len] = b;
            self.inter_len += 1;
        }
    }

    fn begin_sequence(&mut self, state: State) {
        self.state = Some(state);
        self.params.clear();
        self.inter_len = 0;
        self.inter_overflow = false;
    }

    /// CAN, SUB and ESC end any sequence or string in progress the same way
    /// outside OSC strings. Returns whether `b` was one.
    fn interrupt<S: Sink>(&mut self, sink: &mut S, b: u8) -> bool {
        match b {
            0x18 | 0x1a => {
                sink.control(b);
                self.state = None;
                true
            }
            0x1b => {
                self.enter_escape();
                true
            }
            _ => false,
        }
    }

    fn dispatch_csi<S: Sink>(&mut self, sink: &mut S, fin: u8) -> bool {
        self.state = None;
        self.params.end();
        if self.params.overflow || self.inter_overflow {
            return false;
        }
        sink.csi(&Csi {
            params: &self.params,
            inter: &self.inter[..self.inter_len],
            fin,
        });
        sink.stop_here()
    }

    fn end_osc<S: Sink>(&mut self, sink: &mut S, bell: bool) {
        if !self.osc.too_long && !self.osc.ends.is_empty() {
            sink.osc(
                &Osc {
                    data: &self.osc.data,
                    ends: &self.osc.ends,
                },
                bell,
            );
        }
        self.osc.release();
    }

    /// One byte outside ground state; returns whether to stop after it.
    fn step<S: Sink>(&mut self, sink: &mut S, state: State, b: u8) -> bool {
        use State::*;
        if state != OscString && self.interrupt(sink, b) {
            return false;
        }
        match state {
            Escape => match b {
                0x00..=0x1f => sink.control(b),
                0x20..=0x2f => {
                    self.collect(b);
                    self.state = Some(EscapeIntermediate);
                }
                b'[' => self.begin_sequence(CsiEntry),
                b']' => {
                    self.osc.clear();
                    self.state = Some(OscString);
                }
                b'P' => self.begin_sequence(DcsEntry),
                b'X' | b'^' | b'_' => self.state = Some(SosString),
                0x30..=0x7e => {
                    self.state = None;
                    sink.escape(&[], b);
                    return sink.stop_here();
                }
                _ => {}
            },
            EscapeIntermediate => match b {
                0x00..=0x1f => sink.control(b),
                0x20..=0x2f => self.collect(b),
                0x30..=0x7e => {
                    self.state = None;
                    if !self.inter_overflow {
                        sink.escape(&self.inter[..self.inter_len], b);
                    }
                    return sink.stop_here();
                }
                _ => {}
            },
            CsiEntry | CsiParam | CsiIntermediate => match b {
                0x00..=0x1f => sink.control(b),
                b'0'..=b'9' | b';' | b':' if state != CsiIntermediate => {
                    match b {
                        b';' => self.params.separator(false),
                        b':' => self.params.separator(true),
                        _ => self.params.digit(b),
                    }
                    self.state = Some(CsiParam);
                }
                b'<'..=b'?' if state == CsiEntry => {
                    self.collect(b);
                    self.state = Some(CsiParam);
                }
                0x30..=0x3f => self.state = Some(CsiIgnore),
                0x20..=0x2f => {
                    self.collect(b);
                    self.state = Some(CsiIntermediate);
                }
                0x40..=0x7e => return self.dispatch_csi(sink, b),
                _ => {}
            },
            CsiIgnore => match b {
                0x00..=0x1f => sink.control(b),
                0x40..=0x7e => self.state = None,
                _ => {}
            },
            DcsEntry | DcsParam | DcsIntermediate => match b {
                b'0'..=b'9' | b';' | b':' if state != DcsIntermediate => {
                    self.state = Some(DcsParam)
                }
                b'<'..=b'?' if state == DcsEntry => self.state = Some(DcsParam),
                0x30..=0x3f => self.state = Some(DcsIgnore),
                0x20..=0x2f => self.state = Some(DcsIntermediate),
                0x40..=0x7e => self.state = Some(DcsPassthrough),
                _ => {}
            },
            DcsPassthrough => {
                if b == 0x9c {
                    self.state = None;
                }
            }
            DcsIgnore | SosString => {}
            OscString => match b {
                0x07 => {
                    self.state = None;
                    self.end_osc(sink, true);
                }
                0x18 | 0x1a => {
                    self.state = None;
                    self.end_osc(sink, false);
                    sink.control(b);
                }
                0x1b => {
                    self.end_osc(sink, false);
                    self.enter_escape();
                }
                0x00..=0x1f => {}
                b';' => self.osc.separator(),
                _ => self.osc.byte(b),
            },
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records everything as text, merging adjacent prints.
    #[derive(Default)]
    struct Record {
        out: Vec<String>,
        text: String,
        stop_on: Option<u8>,
        last_fin: u8,
    }

    impl Record {
        fn flush(&mut self) {
            if !self.text.is_empty() {
                let t = std::mem::take(&mut self.text);
                self.out.push(format!("text {t:?}"));
            }
        }
        fn done(mut self) -> Vec<String> {
            self.flush();
            self.out
        }
    }

    impl Sink for Record {
        fn print_ascii(&mut self, run: &[u8]) {
            self.text.extend(run.iter().map(|&b| b as char));
        }
        fn print_chars(&mut self, chars: &[char]) {
            self.text.extend(chars);
        }
        fn control(&mut self, byte: u8) {
            self.flush();
            self.out.push(format!("c0 {byte}"));
        }
        fn escape(&mut self, inter: &[u8], fin: u8) {
            self.flush();
            self.out.push(format!("esc {inter:?} {}", fin as char));
        }
        fn csi(&mut self, csi: &Csi<'_>) {
            self.flush();
            let groups: Vec<&[u16]> = (0..csi.params.count())
                .map(|i| csi.params.group(i))
                .collect();
            self.out.push(format!(
                "csi {:?} {:?} {}",
                csi.inter, groups, csi.fin as char
            ));
            self.last_fin = csi.fin;
        }
        fn osc(&mut self, osc: &Osc<'_>, bell: bool) {
            self.flush();
            let ps: Vec<String> = (0..osc.len())
                .map(|i| String::from_utf8_lossy(osc.get(i).unwrap_or(&[])).into())
                .collect();
            self.out.push(format!("osc {ps:?} {bell}"));
        }
        fn stop_here(&self) -> bool {
            self.stop_on == Some(self.last_fin)
        }
    }

    fn run(pieces: &[&[u8]]) -> Vec<String> {
        let mut d = Decoder::default();
        let mut r = Record::default();
        for p in pieces {
            d.feed(&mut r, p);
        }
        r.done()
    }

    #[test]
    fn utf8_maximal_subparts() {
        assert_eq!(run(&[b"\xed\xa0\x80"]), ["text \"\u{fffd}\u{fffd}\""]);
        assert_eq!(run(&[b"\xa0"]), ["text \"\u{fffd}\""]);
        assert_eq!(run(&[b"\xc3A"]), ["text \"\u{fffd}A\""]);
        assert_eq!(run(&[b"\x9b\x9c\xc2\x9b"]), Vec::<String>::new());
        assert_eq!(
            run(&[b"a\xc2\x85b\xe4\xb8\xad\xf0\x9f\x98\x80"]),
            ["text \"ab\u{4e2d}\u{1f600}\""]
        );
        assert_eq!(run(&[b"\xe4\xb8", b"\xad!"]), ["text \"\u{4e2d}!\""]);
        assert_eq!(
            run(&[b"\xe4\xb8\x1b[m"]),
            ["text \"\u{fffd}\"", "csi [] [] m"]
        );
        // F4 then 90: the lead is a subpart of its own; 90 80 80 are lone
        // bytes in 0x80-0x9F and print nothing.
        assert_eq!(run(&[b"\xf4\x90\x80\x80"]), ["text \"\u{fffd}\""]);
        assert_eq!(run(&[b"\xc0\xaf"]), ["text \"\u{fffd}\u{fffd}\""]);
    }

    #[test]
    fn csi_parameters_and_limits() {
        assert_eq!(
            run(&[b"\x1b[1;22:3::4m"]),
            ["csi [] [[1], [22, 3, 0, 4]] m"]
        );
        assert_eq!(run(&[b"\x1b[;m"]), ["csi [] [[0], [0]] m"]);
        assert_eq!(run(&[b"\x1b[99999m"]), ["csi [] [[65535]] m"]);
        assert_eq!(run(&[b"\x1b[?1$p"]), ["csi [63, 36] [[1]] p"]);
        assert_eq!(run(&[b"\x1b[?1$$$p"]), ["csi [63, 36, 36, 36] [[1]] p"]);
        assert_eq!(run(&[b"\x1b[?1$$$$p"]), Vec::<String>::new());
        assert_eq!(run(&[b"\x1b[1?m"]), Vec::<String>::new());
        assert_eq!(run(&[b"\x1b[1 1m"]), Vec::<String>::new());
        let mut many = b"\x1b[".to_vec();
        for i in 1..=33 {
            many.extend_from_slice(format!("{i};").as_bytes());
        }
        many.pop();
        many.push(b'm');
        assert_eq!(run(&[&many]), Vec::<String>::new());
        many.truncate(many.len() - 4);
        many.push(b'm');
        assert_eq!(run(&[&many]).len(), 1);
        assert_eq!(run(&[b"\x1b[3\n1m"]), ["c0 10", "csi [] [[31]] m"]);
        assert_eq!(run(&[b"\x1b[1\x18m"]), ["c0 24", "text \"m\""]);
    }

    #[test]
    fn strings_end_as_specified() {
        assert_eq!(
            run(&[b"\x1b]0;a;b\x07"]),
            ["osc [\"0\", \"a\", \"b\"] true"]
        );
        assert_eq!(
            run(&[b"\x1b]2;x\x1b\\y"]),
            ["osc [\"2\", \"x\"] false", "esc [] \\", "text \"y\""]
        );
        assert_eq!(run(&[b"\x1b]\x07"]), Vec::<String>::new());
        assert_eq!(run(&[b"\x1b];\x07"]), ["osc [\"\", \"\"] true"]);
        assert_eq!(run(&[b"\x1bP1;2|ab\x9cz"]), ["text \"z\""]);
        assert_eq!(run(&[b"\x1bP\x9cq\x9cz"]), ["text \"z\""]);
        assert_eq!(run(&[b"\x1b_a\x9cb\x1b\\z"]), ["esc [] \\", "text \"z\""]);
        let mut long = b"\x1b]0;".to_vec();
        long.extend(std::iter::repeat_n(b'x', MAX_OSC_BYTES + 5));
        long.push(7);
        assert_eq!(run(&[&long]), Vec::<String>::new());
    }

    #[test]
    fn stops_after_the_requested_sequence() {
        let mut d = Decoder::default();
        let mut r = Record {
            stop_on: Some(b'h'),
            ..Record::default()
        };
        let input = b"ab\x1b[?2026hcd";
        let taken = d.feed(&mut r, input);
        assert_eq!(taken, 10);
        let rest = d.feed(&mut r, &input[taken..]);
        assert_eq!(rest, 2);
    }

    /// Random input split at random points gives the same result as the
    /// whole (the run scanners and the byte-by-byte paths agree).
    #[test]
    fn split_points_do_not_matter() {
        let alphabet: &[&[u8]] = &[
            b"a",
            b"Z",
            b" ",
            b"\x1b",
            b"[",
            b"]",
            b"P",
            b"\\",
            b"?",
            b"1",
            b";",
            b":",
            b"m",
            b"h",
            b"\x07",
            b"\x9c",
            b"\x18",
            b"\n",
            b"\xe4\xb8\xad",
            b"\xe4",
            b"\xb8",
            b"\xc3",
            b"\xa9",
            b"\xff",
            b"\x80",
            b"\x7f",
            b"$",
            b"\"",
        ];
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..2000 {
            let len = (next() % 60) as usize;
            let mut input = Vec::new();
            for _ in 0..len {
                input.extend_from_slice(alphabet[(next() % alphabet.len() as u64) as usize]);
            }
            let whole = run(&[&input]);
            let mut pieces = Vec::new();
            let mut at = 0;
            while at < input.len() {
                let n = 1 + (next() % 5) as usize;
                let end = (at + n).min(input.len());
                pieces.push(&input[at..end]);
                at = end;
            }
            assert_eq!(run(&pieces), whole, "input {input:?}");
            let bytes: Vec<&[u8]> = input.chunks(1).collect();
            assert_eq!(run(&bytes), whole, "input {input:?}");
        }
    }
}

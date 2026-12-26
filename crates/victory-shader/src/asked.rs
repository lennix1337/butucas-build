//! The one door through which the translator reads anything beside the
//! container and what the host told it: the `VICTORY_*` switches and the
//! title's facts. What a translation asks here is recorded with what it was
//! told ([`record`]); the shader cache keeps the questions with the
//! translation and asks them again at a later lookup ([`Questions::now`]). All
//! answered alike means the translation would ask the same and be made the
//! same: the translator is a function of its own code, the container, the
//! host's settings and these answers.
//!
//! So the record must be complete. `build.rs` refuses a build in which the
//! translator reads the environment, a file or the title's facts anywhere
//! else, or declares a static of its own (`thread_local!` ones too) that is
//! not named in `KEPT` (`build_sources.rs`) as holding no answer: what is
//! computed once goes in a [`Memo`], which asks its questions again for every
//! program that takes the value. A read that only changes what is printed goes
//! through [`diag_var`] or [`diag_set`] and is not recorded.
//!
//! A question about the title's facts names what of them concerns the program
//! in hand (its entries of a list, the rules for its code's length), so that
//! an edit retranslates the programs it changes and no others.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::env::VarError;
use std::ffi::OsString;
use std::sync::OnceLock;

/// What is asked. The name is a switch's, or a list's with what picks from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Kind {
    /// A switch's value as it stands.
    Value,
    /// Whether it is `1`.
    IsOne,
    /// Whether it is anything but `0` (unset is).
    NotZero,
    /// A list of the facts, whole.
    List,
    /// Its entries that begin with this program's hash (16 hex digits).
    ByHash,
    /// Its entries that begin with this program's container digest.
    ByDigest,
    /// The code lengths its rules are for.
    Lengths,
    /// Its rules for one code length (`list length`).
    Rules,
    /// Whether this program is one `shader.patch_runs` restores, and by what.
    Restore,
    /// The host ray-query sites of this program.
    Rt,
    /// How a program's structure walks are translated where no site is listed for it.
    Walks,
    /// A list that must be strings throughout.
    Strict,
    /// Whether this program is one `VICTORY_LEGACY_MUL_TRUST` names.
    Trusted,
    /// Its place in that list (the counter the live watch gives it).
    TrustedPlace,
}

const KINDS: [Kind; 14] = [
    Kind::Value,
    Kind::IsOne,
    Kind::NotZero,
    Kind::List,
    Kind::ByHash,
    Kind::ByDigest,
    Kind::Lengths,
    Kind::Rules,
    Kind::Restore,
    Kind::Rt,
    Kind::Walks,
    Kind::Strict,
    Kind::Trusted,
    Kind::TrustedPlace,
];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Question {
    kind: Kind,
    name: Cow<'static, str>,
}

thread_local! {
    /// The recordings under way on this thread, the innermost last.
    static RECORDING: RefCell<Vec<BTreeMap<Question, Vec<u8>>>> = const { RefCell::new(Vec::new()) };
}

/// Adds a question to the recording on this thread. The answer is made only if
/// it is new there, and with no borrow held: making one may read, covered.
fn note(kind: Kind, name: impl Into<Cow<'static, str>>, answer: impl FnOnce() -> Vec<u8>) {
    if RECORDING.with_borrow(Vec::is_empty) {
        return;
    }
    let question = Question { kind, name: name.into() };
    if RECORDING.with_borrow(|all| all.last().is_some_and(|top| top.contains_key(&question))) {
        return;
    }
    let answer = answer();
    RECORDING.with_borrow_mut(|all| {
        if let Some(top) = all.last_mut() {
            top.insert(question, answer);
        }
    });
}

/// Puts a recording on this thread for as long as `f` runs and gives what it
/// holds then.
fn recorded<T>(f: impl FnOnce() -> T) -> (T, BTreeMap<Question, Vec<u8>>) {
    struct Level(usize);
    impl Drop for Level {
        fn drop(&mut self) {
            RECORDING.with_borrow_mut(|all| all.truncate(self.0));
        }
    }
    let level = Level(RECORDING.with_borrow_mut(|all| {
        all.push(BTreeMap::new());
        all.len() - 1
    }));
    let value = f();
    let asked = RECORDING.with_borrow_mut(|all| all.pop()).unwrap_or_default();
    drop(level);
    (value, asked)
}

/// Runs `f` and gives what it asked. A recording around this one gets the
/// questions too.
pub fn record<T>(f: impl FnOnce() -> T) -> (T, Asked) {
    let (value, asked) = recorded(f);
    let asked: Vec<_> = asked.into_iter().collect();
    merge(&asked);
    (value, Asked(asked))
}

/// Runs `f` without recording what it asks: for a read whose effect a
/// question already recorded covers whole.
pub(crate) fn covered<T>(f: impl FnOnce() -> T) -> T {
    recorded(f).0
}

fn merge(asked: &[(Question, Vec<u8>)]) {
    RECORDING.with_borrow_mut(|all| {
        if let Some(top) = all.last_mut() {
            for (question, answer) in asked {
                if !top.contains_key(question) {
                    top.insert(question.clone(), answer.clone());
                }
            }
        }
    });
}

/// A value computed once in the process, with the questions its making asked:
/// every use asks them again, so each program that takes the value has them.
pub(crate) struct Memo<T>(OnceLock<(Vec<(Question, Vec<u8>)>, T)>);

impl<T> Memo<T> {
    pub(crate) const fn new() -> Self {
        Memo(OnceLock::new())
    }

    pub(crate) fn get(&self, make: impl FnOnce() -> T) -> &T {
        let (asked, value) = self.0.get_or_init(|| {
            let (value, asked) = recorded(make);
            (asked.into_iter().collect(), value)
        });
        merge(asked);
        value
    }

    /// The value if it was computed, with its questions asked again.
    pub(crate) fn made(&self) -> Option<&T> {
        self.0.get().map(|(asked, value)| {
            merge(asked);
            value
        })
    }
}

fn value_answer(value: Option<&std::ffi::OsStr>) -> Vec<u8> {
    value.map_or_else(|| vec![0], |v| [&[1], v.as_encoded_bytes()].concat())
}

fn entries_answer(entries: &[&str]) -> Vec<u8> {
    let mut out = (entries.len() as u32).to_le_bytes().to_vec();
    for e in entries {
        out.extend_from_slice(e.as_bytes());
        out.push(0);
    }
    out
}

/// A switch's value.
pub(crate) fn var_os(name: &'static str) -> Option<OsString> {
    let value = std::env::var_os(name);
    note(Kind::Value, name, || value_answer(value.as_deref()));
    value
}

/// [`var_os`] as `std::env::var` gives it.
pub(crate) fn var(name: &'static str) -> Result<String, VarError> {
    var_os(name).ok_or(VarError::NotPresent)?.into_string().map_err(VarError::NotUnicode)
}

/// Whether a switch is `1`.
pub(crate) fn is_one(name: &'static str) -> bool {
    let on = std::env::var_os(name).is_some_and(|v| v == "1");
    note(Kind::IsOne, name, || vec![u8::from(on)]);
    on
}

/// Whether a switch is not `0` (a switch that is on unless said).
pub(crate) fn not_zero(name: &'static str) -> bool {
    let on = std::env::var_os(name).is_none_or(|v| v != "0");
    note(Kind::NotZero, name, || vec![u8::from(on)]);
    on
}

/// A switch that changes what is printed or saved aside, never the
/// translation: not recorded.
pub(crate) fn diag_var(name: &'static str) -> Option<OsString> {
    std::env::var_os(name)
}

/// Whether such a switch is set.
pub(crate) fn diag_set(name: &'static str) -> bool {
    diag_var(name).is_some()
}

/// The programs `VICTORY_LEGACY_MUL_TRUST` names, read once: 16-hex title hashes, comma or space apart, or `@` and the
/// path of a file that holds them (a list of hundreds does not fit a command line). Not a question by itself: what a
/// translation asks is [`trusted`] or [`trusted_place`], so that the list may grow without making the others anew.
pub(crate) fn trust_list() -> &'static [u64] {
    &trust_read().0
}

/// Why the list is empty where `VICTORY_LEGACY_MUL_TRUST` is set: the layer says it in its log.
pub(crate) fn trust_fault() -> Option<&'static str> {
    trust_read().1.as_deref()
}

fn trust_read() -> &'static (Vec<u64>, Option<String>) {
    static LIST: Memo<(Vec<u64>, Option<String>)> = Memo::new();
    LIST.get(|| {
        let Ok(value) = std::env::var("VICTORY_LEGACY_MUL_TRUST") else { return (Vec::new(), None) };
        let text = match value.strip_prefix('@') {
            Some(path) => std::fs::read_to_string(path).map_err(|e| format!("{path} cannot be read ({e})")),
            None => Ok(value.clone()),
        };
        let list: Vec<u64> = text.as_deref().map_or_else(|_| Vec::new(), |text| {
            text.split([',', ' ', '\t', '\r', '\n']).filter_map(|h| u64::from_str_radix(h, 16).ok()).collect()
        });
        let fault = match text {
            Err(e) => Some(e),
            Ok(_) => list.is_empty().then(|| "it names no program".to_owned()),
        };
        (list, fault)
    })
}

fn trusted_answer(hash: u64) -> Vec<u8> {
    vec![u8::from(trust_list().contains(&hash))]
}

fn place_answer(hash: u64) -> Vec<u8> {
    trust_list().iter().position(|&h| h == hash).map_or_else(Vec::new, |p| (p as u32).to_le_bytes().to_vec())
}

/// Whether the program of `hash` is one the trust list names.
pub(crate) fn trusted(hash: u64) -> bool {
    let listed = trust_list().contains(&hash);
    note(Kind::Trusted, "", || trusted_answer(hash));
    listed
}

/// The place of the program of `hash` in the trust list.
pub(crate) fn trusted_place(hash: u64) -> Option<usize> {
    let place = trust_list().iter().position(|&h| h == hash);
    note(Kind::TrustedPlace, "", || place_answer(hash));
    place
}

/// A list of the title's facts, whole.
pub(crate) fn list(key: &'static str) -> Vec<&'static str> {
    let entries = victory_core::title::list(key);
    note(Kind::List, key, || entries_answer(&entries));
    entries
}

/// A list whose entries must all be strings (`None` otherwise).
pub(crate) fn strict_list(key: &'static str) -> Option<Vec<&'static str>> {
    let entries = victory_core::title::strict_list(key);
    note(Kind::Strict, key, || strict_answer(entries.as_deref()));
    entries
}

fn strict_answer(entries: Option<&[&str]>) -> Vec<u8> {
    entries.map_or_else(|| vec![0], |e| [vec![1], entries_answer(e)].concat())
}

/// A file beside the facts. Not a question of its own: only for [`covered`]
/// reads, whose use a question about the program names.
pub(crate) fn table_file(name: &str) -> Option<Vec<u8>> {
    victory_core::title::file(name)
}

/// The bytes of a hex string (spaces between them are left out).
pub(crate) fn hex(text: &str) -> Option<Vec<u8>> {
    let digits: Vec<u32> = text.chars().filter(|c| !c.is_whitespace()).map(|c| c.to_digit(16)).collect::<Option<_>>()?;
    digits.len().is_multiple_of(2).then(|| digits.chunks(2).map(|p| (p[0] << 4 | p[1]) as u8).collect())
}

/// The entries of `key` whose first field (up to a `:` or a space) is `id`.
fn naming(key: &str, id: &str) -> Vec<&'static str> {
    victory_core::title::list(key)
        .into_iter()
        .filter(|e| {
            e.trim_start()
                .split([':', ' ', '\t', '\r', '\n'])
                .next()
                .is_some_and(|head| head.eq_ignore_ascii_case(id))
        })
        .collect()
}

/// The entries of `key` for the program in hand, named by its hash (the first
/// 16 hex digits of the BLAKE3 of its container, as logs name it). `hash` must
/// be that of the container being translated.
pub(crate) fn by_hash(key: &'static str, hash: u64) -> Vec<&'static str> {
    let entries = naming(key, &format!("{hash:016x}"));
    note(Kind::ByHash, key, || entries_answer(&entries));
    entries
}

/// The entries of `key` for the program in hand, named by its container's
/// digest. `digest` must be that of the container being translated.
pub(crate) fn by_digest(key: &'static str, digest: &[u8; 16]) -> Vec<&'static str> {
    let entries = naming(key, &hex_of(digest));
    note(Kind::ByDigest, key, || entries_answer(&entries));
    entries
}

/// The code length a rule of a patch list is for: its first field.
fn length(rule: &str) -> Option<usize> {
    rule.split_whitespace().next()?.parse().ok()
}

fn lengths_of(key: &str) -> Vec<usize> {
    let mut all: Vec<usize> = victory_core::title::list(key).into_iter().filter_map(length).collect();
    all.sort_unstable();
    all.dedup();
    all
}

/// The code lengths the rules of `key` are for.
pub(crate) fn lengths(key: &'static str) -> Vec<usize> {
    let all = lengths_of(key);
    note(Kind::Lengths, key, || all.iter().flat_map(|&n| (n as u64).to_le_bytes()).collect());
    all
}

fn rules_of(key: &str, len: usize) -> Vec<&'static str> {
    victory_core::title::list(key).into_iter().filter(|r| length(r) == Some(len)).collect()
}

/// The rules of `key` for code of `len` bytes. Ask only for a length
/// [`lengths`] gave: the question is then asked by few programs.
pub(crate) fn rules(key: &'static str, len: usize) -> Vec<&'static str> {
    let entries = rules_of(key, len);
    note(Kind::Rules, format!("{key} {len}"), || entries_answer(&entries));
    entries
}

fn restore_answer(hash: u64) -> Vec<u8> {
    covered(|| crate::patch::restored_by(hash)).map_or_else(|| vec![0], |rules| [vec![1], entries_answer(&rules)].concat())
}

/// Whether the program of this hash is one the decal patch restores.
pub(crate) fn restore(hash: u64) -> bool {
    let listed = covered(|| crate::patch::restored_by(hash)).is_some();
    note(Kind::Restore, "", || restore_answer(hash));
    listed
}

/// Records what the host ray-query sites say of the program of this hash.
pub(crate) fn rt_sites(hash: u64) {
    note(Kind::Rt, "", || covered(|| crate::emit::sites::answer(hash)));
}

/// Records how a program with a structure walk that no site is listed for is translated.
pub(crate) fn walks() {
    note(Kind::Walks, "", || covered(crate::emit::sites::walks_answer));
}

fn hex_of(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The names a program goes by, taken from its container when a question
/// needs them.
struct Program<'a> {
    container: &'a [u8],
    hash: OnceLock<u64>,
}

impl Program<'_> {
    fn hash(&self) -> u64 {
        *self.hash.get_or_init(|| crate::emit::sites::hash(self.container))
    }

    fn digest(&self) -> Option<[u8; 16]> {
        crate::Container::parse(self.container).ok().map(|c| c.digest)
    }
}

/// The answer `question` gets now, for `program`.
fn answer(question: &Question, program: &Program) -> Vec<u8> {
    let name: &str = &question.name;
    match question.kind {
        Kind::Value => value_answer(std::env::var_os(name).as_deref()),
        Kind::IsOne => vec![u8::from(std::env::var_os(name).is_some_and(|v| v == "1"))],
        Kind::NotZero => vec![u8::from(std::env::var_os(name).is_none_or(|v| v != "0"))],
        Kind::List => entries_answer(&victory_core::title::list(name)),
        Kind::ByHash => entries_answer(&naming(name, &format!("{:016x}", program.hash()))),
        Kind::ByDigest => entries_answer(&program.digest().map_or_else(Vec::new, |d| naming(name, &hex_of(&d)))),
        Kind::Lengths => lengths_of(name).iter().flat_map(|&n| (n as u64).to_le_bytes()).collect(),
        Kind::Rules => entries_answer(
            &name.split_once(' ').and_then(|(key, len)| Some(rules_of(key, len.parse().ok()?))).unwrap_or_default(),
        ),
        Kind::Restore => restore_answer(program.hash()),
        Kind::Rt => covered(|| crate::emit::sites::answer(program.hash())),
        Kind::Walks => covered(crate::emit::sites::walks_answer),
        Kind::Strict => strict_answer(victory_core::title::strict_list(name).as_deref()),
        Kind::Trusted => trusted_answer(program.hash()),
        Kind::TrustedPlace => place_answer(program.hash()),
    }
}

/// Questions and answers as the bytes a cache key is made of: each with its
/// kind and lengths, in the questions' order.
fn keyed<'a>(all: impl Iterator<Item = (&'a Question, Cow<'a, [u8]>)>) -> Vec<u8> {
    let mut out = Vec::new();
    for (question, answer) in all {
        out.push(question.kind as u8);
        out.extend_from_slice(&(question.name.len() as u32).to_le_bytes());
        out.extend_from_slice(question.name.as_bytes());
        out.extend_from_slice(&(answer.len() as u32).to_le_bytes());
        out.extend_from_slice(&answer);
    }
    out
}

/// What one translation asked, with the answers it got.
pub struct Asked(Vec<(Question, Vec<u8>)>);

impl Asked {
    /// For the key of the translation.
    pub fn bytes(&self) -> Vec<u8> {
        keyed(self.0.iter().map(|(q, a)| (q, Cow::Borrowed(a.as_slice()))))
    }

    pub fn questions(&self) -> Questions {
        Questions(self.0.iter().map(|(q, _)| q.clone()).collect())
    }
}

/// The questions of one translation, without their answers: what the cache
/// keeps to ask again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Questions(Vec<Question>);

impl Questions {
    /// The bytes [`Asked::bytes`] would give if the translation of `container`
    /// asked these now.
    pub fn now(&self, container: &[u8]) -> Vec<u8> {
        let program = Program { container, hash: OnceLock::new() };
        keyed(self.0.iter().map(|q| (q, Cow::Owned(answer(q, &program)))))
    }

    /// Asks them into the recording on this thread: for a translation served
    /// from the cache to a caller that records.
    pub fn ask_again(&self, container: &[u8]) {
        let program = Program { container, hash: OnceLock::new() };
        for q in &self.0 {
            note(q.kind, q.name.clone(), || answer(q, &program));
        }
    }

    /// As text, for a file: one question a line.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = String::new();
        for q in &self.0 {
            out.push_str(&format!("{} {}\n", q.kind as u8, q.name));
        }
        out.into_bytes()
    }

    /// [`Questions::encode`] read back; `None` for anything else, a kind this
    /// build does not know included.
    pub fn decode(bytes: &[u8]) -> Option<Questions> {
        std::str::from_utf8(bytes)
            .ok()?
            .lines()
            .map(|line| {
                let (kind, name) = line.split_once(' ')?;
                let kind = *KINDS.get(kind.parse::<usize>().ok()?)?;
                Some(Question { kind, name: name.to_owned().into() })
            })
            .collect::<Option<Vec<_>>>()
            .map(Questions)
    }

    /// The switches asked, for reports.
    pub fn switches(&self) -> impl Iterator<Item = &str> {
        self.0.iter().filter(|q| matches!(q.kind, Kind::Value | Kind::IsOne | Kind::NotZero)).map(|q| &*q.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A kind is kept on disk as its number: out of order, a translation that asked it is never
    // found again and is made anew at every start.
    #[test]
    fn a_question_reads_back_as_it_was_kept() {
        let all = Questions(KINDS.iter().map(|&kind| Question { kind, name: "n".into() }).collect());
        assert_eq!(Questions::decode(&all.encode()), Some(all));
    }

    #[test]
    fn a_recording_holds_what_was_asked_and_a_memo_asks_again() {
        static MEMO: Memo<bool> = Memo::new();
        let ask = || record(|| *MEMO.get(|| is_one("VICTORY_TEST_ASKED_MEMO")));
        let (first, a) = ask();
        let (second, b) = ask();
        assert_eq!((first, second), (false, false));
        assert_eq!(a.bytes(), b.bytes());
        assert_eq!(a.questions().switches().collect::<Vec<_>>(), ["VICTORY_TEST_ASKED_MEMO"]);
        // nothing asked outside its own recording
        let (_, none) = record(|| ());
        assert!(none.bytes().is_empty());
    }

    #[test]
    fn inner_recordings_reach_the_outer_and_covered_reads_do_not() {
        let (_, outer) = record(|| {
            record(|| var_os("VICTORY_TEST_ASKED_INNER"));
            covered(|| var_os("VICTORY_TEST_ASKED_COVERED"));
            diag_set("VICTORY_TEST_ASKED_DIAG");
        });
        assert_eq!(outer.questions().switches().collect::<Vec<_>>(), ["VICTORY_TEST_ASKED_INNER"]);
    }

    #[test]
    fn questions_come_back_and_answer_the_same() {
        let (_, asked) = record(|| {
            is_one("VICTORY_TEST_ASKED_ONE");
            not_zero("VICTORY_TEST_ASKED_ZERO");
            let _ = var("VICTORY_TEST_ASKED_VALUE");
            by_hash("emit.cube_arrays", 1);
            by_digest("emit.wide_kernels", &[0; 16]);
            lengths("shader.patch");
            rules("shader.patch", 64);
            restore(1);
            rt_sites(1);
            list("emit.water_init");
        });
        let questions = Questions::decode(&asked.questions().encode()).unwrap();
        assert_eq!(questions, asked.questions());
        // (a container of no list: the questions about "this program" get the empty answers the
        // made-up hash above got)
        assert_eq!(questions.now(b"not a container"), asked.bytes());
        assert!(Questions::decode(b"200 VICTORY_X\n").is_none());
        assert!(Questions::decode(b"nonsense\n").is_none());
    }
}

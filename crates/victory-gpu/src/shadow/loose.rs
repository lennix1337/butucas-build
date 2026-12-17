//! Copies of ranges outside a registered buffer (`loose`), the cache of their
//! answers, `new_window` and `exact` copies.
//! Called from the list threads and the submit thread; the maps are sharded or
//! behind one short lock. Guards rule 3. Neighbours: `lookup`, `registry`.

use super::*;

/// Copies of title memory outside buffers, by (start, length).
pub(super) static LOOSE: crate::sharded::RwLock<BTreeMap<(u64, u64), Arc<Shadow>>> = crate::sharded::RwLock::new(BTreeMap::new());

/// What an ask of `[address, end)` leaves on the window that answers it:
/// when it was last used, the span asked for, how hot it is.
pub(super) fn note_ask(shadow: &Shadow, address: u64, end: u64, unsized_ask: bool) {
    // (Read first: the lines are shared by all recording threads.)
    let now = crate::host::moment();
    if shadow.used.load(Ordering::Relaxed) != now {
        shadow.used.store(now, Ordering::Relaxed);
    }
    if shadow.asked[0].load(Ordering::Relaxed) > address {
        shadow.asked[0].fetch_min(address, Ordering::Relaxed);
    }
    if shadow.asked[1].load(Ordering::Relaxed) < end {
        shadow.asked[1].fetch_max(end, Ordering::Relaxed);
    }
    if unsized_ask {
        shadow.unsized_asks.fetch_add(1, Ordering::Relaxed);
    }
    if hot_on() {
        // What the ask can read of it: its range, or from its address to
        // the window's end when it gave no length (a root view).
        // A root view's reach is capped at 64 KiB (a guess: the size of
        // the largest constant block a draw binds), not the window's end:
        // a window of many small root blocks was scored as 4 MiB an ask.
        const UNSIZED_REACH: u64 = 64 << 10;
        let reach = if unsized_ask {
            shadow.start.saturating_add(shadow.len).saturating_sub(address).min(UNSIZED_REACH)
        } else {
            end - address
        };
        shadow.hot[0].fetch_add(reach.min(shadow.len), Ordering::Relaxed);
    }
}

/// An ask a thread remembers the answer of: (address, end, flags of
/// [`loose_flags`]), the count of changes ([`copies_mark`]) it was answered
/// at, and the window.
pub(super) type LooseFound = (u64, u64, u8, u64, std::sync::Weak<Shadow>);

thread_local! {
    /// The answers of [`loose`] a thread remembers (`VICTORY_BUFFER_COPY_FAST`).
    /// Memory outside buffer objects is asked for draw after draw: each ask
    /// walked up to 64 nodes of the buffer map for nothing, then took the
    /// windows' lock and a reference count that all recording threads share
    /// (6 % of the list threads' time, profile f-prof-1129-1107).
    pub(super) static LOOSE_FOUND: std::cell::RefCell<Vec<LooseFound>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Whether [`LOOSE_FOUND`] is used: `VICTORY_BUFFER_COPY_FAST`, off; live.
/// Off, nothing is read from it or put into it, and what it holds is old
/// by the next change of [`loose_mark`] whatever the switch did.
pub(super) fn loose_fast() -> bool {
    crate::toggled_off!("VICTORY_BUFFER_COPY_FAST")
}

/// How often a buffer was registered in each MiB of memory (by its number, modulo): what a
/// window answered is old once a buffer is made over that memory, which `VICTORY_FOUND_KEEP`
/// does not count in [`BUFFERS_CHANGED`].
pub(super) static REGISTERED: [std::sync::atomic::AtomicU32; 1 << 12] = [const { std::sync::atomic::AtomicU32::new(0) }; 1 << 12];

/// A buffer is in the map now (called under the map's lock).
pub(super) fn registered(start: u64, end: u64) {
    for cell in (start >> 20..=(end.max(start + 1) - 1) >> 20).take(1 << 12) {
        REGISTERED[cell as usize & 0xfff].fetch_add(1, Ordering::SeqCst);
    }
}

/// `VICTORY_LOOSE_CACHE=1` (off by default, live with `VICTORY_AB`):
/// 1) remembers `VICTORY_LOOSE_READ_FIRST` hits in `LOOSE_FOUND` (previously skipped),
/// 2) keys sized non-`any` asks in unregistered 1 MiB cells by their loose window `(start, len)`
///    instead of exact `(address, end)`, so dynamic buffer views at different offsets in the same
///    loose window hit the thread-local cache without walking `BUFFERS` and `LOOSE`.
pub(super) fn loose_cache() -> bool {
    crate::toggled_off!("VICTORY_LOOSE_CACHE")
}

/// The count of changes an ask outside buffers is answered at, and whether no buffer has ever
/// been registered in the 1 MiB cell(s) covering `[address, end)`; none for a long ask.
pub(super) fn loose_mark(address: u64, end: u64) -> Option<(u64, bool)> {
    let (first, last) = (address >> 20, (end - 1) >> 20);
    let cell = |c: u64| u64::from(REGISTERED[c as usize & 0xfff].load(Ordering::SeqCst));
    let made = match last - first {
        0 => cell(first),
        1 => cell(first).wrapping_add(cell(last)),
        _ => return None,
    };
    Some((copies_mark().wrapping_add(made), made == 0))
}

pub(super) fn loose_flags(unsized_ask: bool, any: bool) -> u8 {
    u8::from(unsized_ask) | u8::from(any) << 1
}

/// Key for [`LOOSE_FOUND`]: `(k0, k1, flags)`. With [`loose_cache`], sized non-`any` asks in
/// 1 MiB cells with zero registered buffers key by their loose window instead of exact `(address, end)`.
pub(super) fn loose_cache_key(address: u64, end: u64, unsized_ask: bool, any: bool, unreg: bool) -> (u64, u64, u8) {
    if loose_cache() && unreg && !unsized_ask && !any {
        let (ws, wl) = window_of(address, end, window());
        (ws, wl, loose_flags(false, false) | 4)
    } else {
        (address, end, loose_flags(unsized_ask, any))
    }
}

/// The window this thread remembers for an ask, if nothing that could have
/// changed the answer happened since (a buffer made or let go, a window let
/// go or replaced: [`copies_mark`]; a copy let go for good: `dead`). It
/// leaves on the window what the ask would have ([`note_ask`]).
pub(super) fn loose_remembered(
    address: u64,
    end: u64,
    unsized_ask: bool,
    any: bool,
    mark: u64,
    unreg: bool,
) -> Option<Arc<Shadow>> {
    let (k0, k1, flags) = loose_cache_key(address, end, unsized_ask, any, unreg);
    let shadow = LOOSE_FOUND.with(|f| {
        let f = f.borrow();
        let (a, e, fl, at, shadow) = f.get(found_at(k0, k1))?;
        ((*a, *e, *fl, *at) == (k0, k1, flags, mark)).then(|| shadow.upgrade()).flatten()
    })?;
    // As in [`found`]: whoever lets a copy go finds it held now, or had
    // counted before.
    std::sync::atomic::fence(Ordering::SeqCst);
    if shadow.dead.load(Ordering::Acquire) || loose_mark(address, end) != Some((mark, unreg)) {
        return None;
    }
    note_ask(&shadow, address, end, unsized_ask);
    Some(shadow)
}

/// Remembers the window that answered an ask while `mark` was the count.
pub(super) fn loose_remember(
    address: u64,
    end: u64,
    unsized_ask: bool,
    any: bool,
    mark: u64,
    unreg: bool,
    shadow: &Arc<Shadow>,
) {
    let (k0, k1, flags) = loose_cache_key(address, end, unsized_ask, any, unreg);
    LOOSE_FOUND.with(|f| {
        let mut f = f.borrow_mut();
        if f.len() < found_most() {
            f.resize_with(found_most(), || (0, 0, 0, 0, std::sync::Weak::new()));
        }
        f[found_at(k0, k1)] = (k0, k1, flags, mark, Arc::downgrade(shadow));
    });
}

pub(super) fn loose(address: u64, end: u64, unsized_ask: bool, any: bool, mark: Option<(u64, bool)>) -> Option<Arc<Shadow>> {
    let (cell, _) = window_of(address, end, WINDOW);
    let named = window_of(address, end, if unsized_ask { WINDOW } else { window() });
    // Under the lock, with the handing out: see `let_go_idle`.
    let note = |shadow: &Shadow| note_ask(shadow, address, end, unsized_ask);
    // The window is there already (nearly always): readers share the lock.
    if !(unsized_ask && tails()) && !(any && fine() && !unsized_ask) {
        let map = LOOSE.read().unwrap_or_else(|e| e.into_inner());
        if let Some(shadow) = map.get(&named) {
            note(shadow);
            let shadow = shadow.clone();
            if let Some((mark_val, unreg)) = mark {
                loose_remember(address, end, unsized_ask, any, mark_val, unreg, &shadow);
            }
            return Some(shadow);
        }
    }
    let key_in = |map: &BTreeMap<(u64, u64), Arc<Shadow>>| {
        if unsized_ask && tails() {
            let there = map.range((cell, 0)..=(address, u64::MAX)).map(|(key, _)| *key);
            longest_tail(there, address, end).unwrap_or_else(|| tail_of(address, end))
        } else if any && fine() && !unsized_ask {
            // The windows that begin in the ask's cell at or below the ask (one
            // that begins in a cell below and reaches this far is passed over:
            // the ask then makes its own).
            let there = map.range((cell, 0)..=(address, u64::MAX)).map(|(key, _)| *key);
            holder(there, address, end).unwrap_or(named)
        } else {
            named
        }
    };
    // `VICTORY_LOOSE_READ_FIRST=1` (off; live): those asks too look with the
    // lock shared first. They took it alone, all six list threads for every
    // ask, 1.7 ms a frame of each one's waiting (p4-1129-1516).
    if crate::toggled_off!("VICTORY_LOOSE_READ_FIRST") {
        let map = LOOSE.read().unwrap_or_else(|e| e.into_inner());
        if let Some(shadow) = map.get(&key_in(&map)) {
            note(shadow);
            let shadow = shadow.clone();
            if loose_cache()
                && let Some((mark_val, unreg)) = mark
            {
                loose_remember(address, end, unsized_ask, any, mark_val, unreg, &shadow);
            }
            return Some(shadow);
        }
    }
    let mut map = LOOSE.write().unwrap_or_else(|e| e.into_inner());
    let (start, len) = key_in(&map);
    if let Some(shadow) = map.get(&(start, len)) {
        note(shadow);
        return Some(shadow.clone());
    }
    // `VICTORY_INPLACE_CARD=1` (off by default, read once, not live): a window
    // that would be opened in place gets an ordinary copy with a card side
    // instead, if the card has room for one (`window_card_for`: the cap of
    // `VICTORY_CARD_WINDOWS_MB`, a fifth of the budget free). Where the bytes
    // are: title memory (private, write-watched) -> the CPU's copy in the PC's
    // memory -> the card's side, so each changed piece goes over the bus once
    // per change, and the shaders' repeated reads (one 0.5 MB window named by
    // dozens of dispatches: g2-1129-1559 read 225 MB a frame over the bus from
    // 199 windows in place) hit the card. The side is stale only when the title
    // writes the memory, which the write watch of the copy already sees as for
    // any window; shader writes are landed by the copy's rules as before. Chosen
    // here, at the window's creation, so every descriptor names the card side
    // from the start. No room: the window is opened in place as before.
    if inplace_card()
        && (crate::inplace::level() > 0 || crate::port::on())
        && let Some(shadow) = new_window(start, len, false).filter(|w| w.carded())
    {
        note(&shadow);
        map.insert((start, len), shadow.clone());
        return Some(shadow);
    }
    // In place, if asked for and the window's memory can be opened: the
    // window is the title's own memory, with nothing to copy.
    if let Some(placed) = crate::native_r2::place_for(start, len, true)
        .or_else(|| crate::port::place_for(start, len, true))
        .or_else(|| crate::inplace::place_for(start, len, true))
    {
        let shadow = Arc::new(Shadow::placed(placed, start, len, true));
        note(&shadow);
        map.insert((start, len), shadow.clone());
        return Some(shadow);
    }
    // One buffer in the card's memory, filled by the CPU through the bus.
    if let Some((buffer, data)) = window_mapped_for(len) {
        crate::host::name(&buffer, || format!("title memory {start:#x}+{len:#x} mapped on the card"));
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let mut shadow = Shadow::new(buffer, data, gpu, start, len);
        shadow.window = true;
        shadow.mapped = true;
        let shadow = Arc::new(shadow);
        note(&shadow);
        map.insert((start, len), shadow.clone());
        return Some(shadow);
    }
    let shadow = new_window(start, len, false)?;
    note(&shadow);
    map.insert((start, len), shadow.clone());
    Some(shadow)
}

/// A copy of the window `[start, start + len)` of title memory outside
/// buffers, with a card side if there is room for one ([`window_card_for`]),
/// not yet in the table. With `card_only` (a swap of [`rebalance_hot`]): only
/// with a card side in the card's own memory, else `None`.
pub(super) fn new_window(start: u64, len: u64, card_only: bool) -> Option<Arc<Shadow>> {
    let (buffer, data) = host()?.copy_buffer(len)?;
    crate::host::name(&buffer, || format!("title memory {start:#x}+{len:#x}"));
    // With room for windows on the card (`window_card_most`): shaders get a
    // buffer there, and the one just made is the CPU's side.
    let (buffer, card, used) = match if card_only { window_room_for(len) } else { window_card_for(len) } {
        Some((on_card, used)) => {
            crate::host::name(&on_card, || format!("title memory {start:#x}+{len:#x} on the card"));
            let card = Card {
                staging: Some(buffer),
                before: Mutex::default(),
                dirty: Mutex::default(),
                sent: Mutex::default(),
                touched: Default::default(),
                size: len,
            };
            (on_card, Some(card), used)
        }
        None if card_only => return None,
        None => (buffer, None, false),
    };
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    tracing::debug!(
        start = format_args!("{start:#x}"),
        len,
        "loose memory copied to the host"
    );
    let mut shadow = Shadow::new(buffer, data, gpu, start, len);
    shadow.window = true;
    shadow.card = card;
    let shadow = Arc::new(shadow);
    if shadow.card.is_some() {
        note_carded(&shadow);
    }
    if used {
        shadow.resend(0, len as usize);
    }
    Some(shadow)
}

/// Copies of single buffer views' own bytes ([`exact`]), by (start,
/// bytes), each with the asking that last took it; and the askings so far.
#[allow(clippy::type_complexity)]
pub(super) static EXACT: Mutex<(u64, BTreeMap<(u64, u64), (Arc<Shadow>, u64)>)> = Mutex::new((0, BTreeMap::new()));

/// The asking ([`EXACT`]'s count) at which the next look at idle copies is
/// due, with `VICTORY_EXACT_SWEEP_RARE`.
pub(super) static EXACT_NEXT_SWEEP: AtomicU64 = AtomicU64::new(0);

/// Since the last frame line: askings for such copies, and copies made.
pub(super) static EXACT_STATS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// A copy of the title memory `[address, address + len)` that starts at
/// `address` itself: for a buffer view whose bytes do not start on an
/// element of the copy its buffer has (`descriptor/host.rs` `view_home`).
/// A host view counts its first element from its buffer's start; a console
/// view starts at any address, and the title places views at ring
/// positions inside its big GPU heap. Such a view was refused and its slot
/// read zeros ("buffer view not on an element of its host copy", in every
/// run; upstream VIctory 86a5ed6 found its meshlet culling constants and
/// colour-bake parameter blocks among them and gives each a copy of its
/// own bytes, as here).
///
/// The copy is brought up to date and written back like any other (a list
/// refreshes the copy its view's slot shows, `buffer_copy`). Kept by
/// (start, bytes) for as long as a list or a slot holds it; of the others,
/// those not asked for lately go once there are many (ring positions
/// change every frame).
pub(crate) fn exact(address: u64, len: u64) -> Option<Arc<Shadow>> {
    /// Copies kept before the idle ones are looked for, and the askings an
    /// idle one stays for.
    const MANY: usize = 256;
    const LATELY: u64 = 512;
    /// The largest, and no view the title made on purpose: off its dwords.
    const MOST: u64 = 64 << 20;
    // (Never of a piece's address: there is no memory there to copy.)
    if len == 0 || len > MOST || !address.is_multiple_of(4) || crate::pieces::holds(address, len) {
        return None;
    }
    EXACT_STATS[0].fetch_add(1, Ordering::Relaxed);
    let mut guard = EXACT.lock().unwrap_or_else(|e| e.into_inner());
    let (tick, map) = &mut *guard;
    *tick += 1;
    let now = *tick;
    if let Some((shadow, used)) = map.get_mut(&(address, len)) {
        *used = now;
        shadow.used.store(crate::host::moment(), Ordering::Relaxed);
        return Some(shadow.clone());
    }
    // With `VICTORY_EXACT_SWEEP_RARE` (off, live): the look at every copy
    // (a COM add-ref and release each, under the lock every constant view's
    // make waits for: 13 % of the pass threads in profile f-prof-1129-1107)
    // is made once in a while, not at every miss while the map is full of
    // copies asked for lately, and the cheap tests come before the COM one.
    // Only how late an idle copy goes changes.
    let rare = crate::toggled_off!("VICTORY_EXACT_SWEEP_RARE");
    if map.len() >= MANY && (!rare || now >= EXACT_NEXT_SWEEP.load(Ordering::Relaxed)) {
        if rare {
            EXACT_NEXT_SWEEP.store(now + MANY as u64 / 4, Ordering::Relaxed);
            map.retain(|_, (shadow, used)| {
                *used + LATELY > now || Arc::strong_count(shadow) > 1 || crate::host::references(&shadow.buffer) > 1
            });
        } else {
            // Held by the map alone (no list), its buffer by the copy alone (no
            // slot shows it), and not asked for lately.
            map.retain(|_, (shadow, used)| {
                Arc::strong_count(shadow) > 1 || crate::host::references(&shadow.buffer) > 1 || *used + LATELY > now
            });
        }
    }
    // The host buffer's GPU virtual address is rarely a multiple of 256 on its
    // own (the console's constant buffers are 16-byte aligned), and a constant
    // buffer view needs one. Allocate a little room and start the copy at the
    // first offset that lands on 256, so the view's base address is aligned and
    // the shader's constants read from the right place.
    let alloc = len.next_multiple_of(256) + 256;
    let (buffer, base_data) = host()?.copy_buffer(alloc)?;
    crate::host::name(&buffer, || format!("title view {address:#x}+{len:#x}"));
    // SAFETY: a live buffer.
    let base_gpu = unsafe { buffer.GetGPUVirtualAddress() };
    let off = (256 - (base_gpu % 256)) % 256;
    let gpu = base_gpu + off;
    // SAFETY: `alloc` covers `off + len`.
    let data = unsafe { base_data.add(off as usize) };
    let mut shadow = Shadow::new(buffer, data, gpu, address, len);
    shadow.bias = off;
    let shadow = Arc::new(shadow);
    map.insert((address, len), (shadow.clone(), now));
    EXACT_STATS[1].fetch_add(1, Ordering::Relaxed);
    OWN_MADE.fetch_add(1, Ordering::Relaxed);
    Some(shadow)
}

/// Copies of single views' bytes made since the start.
pub(crate) static OWN_MADE: AtomicU64 = AtomicU64::new(0);

/// With the frame line: the buffer views that got a copy of their own
/// bytes ([`exact`]), per frame over `frames`, and the copies kept now.
/// Nothing while there are none.
pub(crate) fn exact_line(frames: f64) {
    let [asked, made] = [0, 1].map(|i| EXACT_STATS[i].swap(0, Ordering::Relaxed));
    if asked == 0 {
        return;
    }
    let kept = EXACT.lock().unwrap_or_else(|e| e.into_inner()).1.len();
    tracing::info!(
        "buffer views off their copy's elements (they were refused and read zeros; VICTORY_VIEW_BYTES=0 refuses them again): \
         {:.1} asked for per frame, {:.1} copies of their own bytes made per frame, {kept} kept",
        asked as f64 / frames,
        made as f64 / frames
    );
}

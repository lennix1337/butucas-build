#!/usr/bin/env python3
"""Compiles the replacement shaders for VICTORY_SHADER_REPLACE (crates/victory-gpu/src/pipeline/replace.rs).

The HLSL is derived from the title's programs, so it lives outside the repository:
  <root>/src/<water|compute|pixel|rt>/<16 hex>.<stage>.hlsl      (default <root>: VICTORY_TITLE_DIR/../shaders-replace)
and the output is <root>/out/<group>/<16 hex>.<stage>.dxil, with <root>/out/hlsl/ holding the text that was compiled.

The sources are written for the root signature of the CNF-Larp fork. This script adapts the text to ours, and only
the text of the binding layer:
  - their lists of view slots (t252 space1): a view table entry here *is* the view heap slot, so the list is the
    identity (byte offset / 4);
  - their per-slot raw view shifts (t253 space1): zero here, a view off 16 bytes gets a copy of its own bytes
    (VICTORY_VIEW_BYTES);
  - their constants read as raw bytes: a constant buffer slot holds a constant buffer view here, so a slot marked
    as constants (bit 31, where their text picked the heap's raw view) is read through ConstantBuffer<>.
The ray-tracing programs (rt, host ray tracing, VICTORY_RT_HOST=1) have beside them the structure views they
trace (.views), the layout of their user data (.userdata) and, some, their samplers (.interface).
The view heap's null slot (999999) and the absence of raw twins are literals of the sources: the layer refuses the
replacements on a host whose view heap differs.
"""
import os, pathlib, re, shutil, subprocess, sys

STAGES = {"compute": "cs_6_6", "pixel": "ps_6_6", "vertex": "vs_6_6", "mesh": "ms_6_6"}
GROUPS = ("water", "compute", "pixel", "rt")

PRELUDE = """
struct ReplaceTableLists
{
    uint Load(uint at) { return at >> 2u; }
    uint2 Load2(uint at) { return (at >> 2u) + uint2(0u, 1u); }
    uint3 Load3(uint at) { return (at >> 2u) + uint3(0u, 1u, 2u); }
    uint4 Load4(uint at) { return (at >> 2u) + uint4(0u, 1u, 2u, 3u); }
    template<typename T> T Load(uint at) { return (T)(at >> 2u); }
};
struct ReplaceViewShifts
{
    uint Load(uint at) { return 0u; }
    template<typename T> T Load(uint at) { return (T)0u; }
};
// A constant buffer of the view heap, and a buffer of it: bit 31 of the slot says which.
struct ReplaceConstants { uint4 r[4096]; };
uint replace_constant(uint slot, uint at)
{
    ConstantBuffer<ReplaceConstants> c = ResourceDescriptorHeap[NonUniformResourceIndex(slot & 0x7fffffffu)];
    return c.r[min(at >> 4u, 4095u)][(at >> 2u) & 3u];
}
struct ReplaceRaw
{
    uint s;
    uint Load(uint at)
    {
        if (s & 0x80000000u) { return replace_constant(s, at); }
        ByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)];
        return b.Load(at);
    }
    uint2 Load2(uint at)
    {
        if (s & 0x80000000u) { return uint2(replace_constant(s, at), replace_constant(s, at + 4u)); }
        ByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)];
        return b.Load2(at);
    }
    uint3 Load3(uint at)
    {
        if (s & 0x80000000u) { return uint3(replace_constant(s, at), replace_constant(s, at + 4u), replace_constant(s, at + 8u)); }
        ByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)];
        return b.Load3(at);
    }
    uint4 Load4(uint at)
    {
        if (s & 0x80000000u) { return uint4(replace_constant(s, at), replace_constant(s, at + 4u), replace_constant(s, at + 8u), replace_constant(s, at + 12u)); }
        ByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)];
        return b.Load4(at);
    }
    template<typename T> T Load(uint at) { return (T)Load(at); }
    // the view's size in bytes, as the console program reads it from the buffer descriptor (a constant buffer view
    // of a marked slot is not a byte address buffer: its size is the 64 KiB the sources take constants to be)
    void GetDimensions(out uint n)
    {
        if (s & 0x80000000u) { n = 65536u; return; }
        ByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)];
        b.GetDimensions(n);
    }
};
ReplaceRaw replace_raw(uint slot) { ReplaceRaw r; r.s = slot; return r; }
// A native root constant buffer of the fork, here the constant buffer view at a heap slot, as an array of rows.
struct ReplaceCbvRows
{
    uint s;
    uint4 operator[](uint i)
    {
        ConstantBuffer<ReplaceConstants> c = ResourceDescriptorHeap[NonUniformResourceIndex(s)];
        return c.r[min(i, 4095u)];
    }
};
"""


def balanced(text, open_at, opening, closing):
    """The index of the bracket closing the one at open_at."""
    depth = 0
    for i in range(open_at, len(text)):
        if text[i] == opening:
            depth += 1
        elif text[i] == closing:
            depth -= 1
            if depth == 0:
                return i
    raise ValueError("unbalanced brackets")


NULLS = r"(?:999999u|NULL_SLOT|NULL_VIEW_SLOT)"
HEAP = r"(?:606783u|HEAP_VIEW_SLOT)"


def function_name_at(text, at):
    """The name of the function whose body holds the index `at` (the last `name(...) {` before it)."""
    name = None
    for m in re.finditer(r"\b(\w+)\s*\([^()]*\)\s*\{", text[:at]):
        name = m.group(1)
    return name or ""


def pick_is_raw(text, pick_at):
    """Whether the heap view pick at `pick_at` (`<c> ? <heap view> : e`) opens a raw buffer of a table, not a
    constant view. The fork's text says so by the byte base beside the pick: `<c> ? (e << 4u) : 0u` for a constant
    view (no shift of its own), `<c> ? (e << 4u) : <load of the view's shift>` for a raw one. A pick with no such
    base is told by the name of its function (`raw`). Until 19/12 every pick inside a clamp was taken
    for a constant view: the raw openers of the foliage and ped programs read the material tables as constant
    buffers."""
    cond = re.search(r"([A-Za-z_]\w*)\s*\)*\s*$", text[max(0, pick_at - 80) : pick_at])
    if cond:
        # (the nearest one either side: a translation's base may be computed after the pick that uses its flag)
        bases = list(re.finditer(r"\b" + cond.group(1) + r"\s*\?\s*\(?\s*\w+\s*<<\s*4u\s*\)?\s*:\s*([^;,)]+)", text))
        if bases:
            return min(bases, key=lambda b: abs(b.start() - pick_at)).group(1).strip() != "0u"
    return "raw" in function_name_at(text, pick_at).lower()


def mark_constants(text):
    """The fork picks, for a constant view of a table, the heap's raw view when the table word has its top bit set.
    Here that bit is never set, a constant slot holds a constant buffer view, and the slot is marked with bit 31
    (ReplaceRaw reads a marked slot as constants). The shapes the sources use, one at a time as they come:
      min(<c> ? <heap view> : e, <null>)                    the pick inside the clamp;
      ResourceDescriptorHeap[<c> ? <heap view> : e]         the pick as the index, not clamped;
      uint idx = <c> ? <heap view> : e;                     a pick kept in a local: of a constant view when the
                                                            function's name says cbv (open_cbv), else of a raw
                                                            view, whose heap branch is dead here (no word has the bit).
    """
    pick = re.compile(r"\?\s*" + HEAP + r"\s*:\s*")
    local = re.compile(r"\buint\s+(\w+)\s*=\s*([^;?]+?)\?\s*" + HEAP + r"\s*:\s*([^;]+);")
    index = re.compile(r"ResourceDescriptorHeap\[\s*[^\[\]?]+\?\s*" + HEAP + r"\s*:\s*")
    while True:
        m = pick.search(text)
        if not m:
            return text
        # the enclosing min( ... , null)
        start = None
        at = 0
        for call in re.finditer(r"\bmin\(", text[: m.start()]):
            if balanced(text, call.end() - 1, "(", ")") > m.start():
                start, at = call.start(), call.end() - 1
        if start is not None:
            end = balanced(text, at, "(", ")")
            rest = text[m.end() : end]
            # rest: "e, 999999u" or "e), 999999u" when the choice is parenthesised
            slot = re.match(r"\s*([A-Za-z_][\w.]*)\s*\)*\s*,\s*" + NULLS + r"\s*$", rest)
            if not slot:
                raise ValueError("a heap view pick of an unknown shape: " + text[start : end + 1])
            if pick_is_raw(text, m.start()):
                # a raw buffer of a table: a raw view here too, its heap branch (a word with its top bit) never
                # happens, and the slot is not marked as constants
                text = text[:start] + f"min({slot.group(1)}, 999999u)" + text[end + 1 :]
            else:
                text = text[:start] + f"(min({slot.group(1)}, 999999u) | 0x80000000u)" + text[end + 1 :]
            continue
        lm = local.search(text, max(0, text.rfind("\n", 0, m.start())))
        if lm and lm.start() < m.start() < lm.end():
            name = lm.group(1)
            if "cbv" in function_name_at(text, lm.start()).lower():
                # the marked value is already clamped; a later min(idx, null) would lose the mark, so it goes
                body_end = text.find("\n}", lm.end())
                body = re.sub(r"\bmin\(" + name + r",\s*" + NULLS + r"\)", name, text[lm.end() : body_end])
                text = (text[: lm.start()] + f"uint {name} = (min({lm.group(3).strip()}, 999999u) | 0x80000000u);"
                        + body + text[body_end:])
            else:
                text = text[: lm.start()] + f"uint {name} = {lm.group(3).strip()};" + text[lm.end() :]
            continue
        im = index.search(text, max(0, m.start() - 200))
        if im and im.end() == m.end():
            close = balanced(text, text.index("[", im.start()), "[", "]")
            rest = text[im.end() : close].strip()
            text = text[: im.start()] + f"ResourceDescriptorHeap[(min({rest}, 999999u) | 0x80000000u)" + text[close:]
            continue
        raise ValueError("a heap view pick outside a min: " + text[m.start() - 60 : m.end() + 40])


def wrap_raw(text):
    """Every ByteAddressBuffer taken from the heap becomes a ReplaceRaw."""
    # a function that returns a heap buffer in one statement
    pattern = re.compile(r"\bByteAddressBuffer(\s+\w+\s*\([^)]*\)\s*\{\s*)return\s+ResourceDescriptorHeap\[")
    while True:
        m = pattern.search(text)
        if not m:
            break
        close = balanced(text, m.end() - 1, "[", "]")
        index = text[m.end() : close]
        text = text[: m.start()] + "ReplaceRaw" + m.group(1) + "return replace_raw(" + index + ")" + text[close + 1 :]
    pattern = re.compile(r"\bByteAddressBuffer(\s+\w+\s*=\s*)ResourceDescriptorHeap\[")
    while True:
        m = pattern.search(text)
        if not m:
            break
        close = balanced(text, m.end() - 1, "[", "]")
        index = text[m.end() : close]
        text = text[: m.start()] + "ReplaceRaw" + m.group(1) + "replace_raw(" + index + ")" + text[close + 1 :]
    # parameters, locals and returns of that type
    text = re.sub(r"(?<![\w])ByteAddressBuffer(?=\s+\w+\s*[(),;=])", "ReplaceRaw", text)
    # a function of that type that returns a heap view at any statement, not only as its single one
    out, at = [], 0
    for fn in re.finditer(r"\bReplaceRaw\s+\w+\s*\([^)]*\)\s*\{", text):
        if fn.start() < at:
            continue
        end = balanced(text, fn.end() - 1, "{", "}")
        body = text[fn.end() : end]
        while True:
            m = re.search(r"\breturn\s+ResourceDescriptorHeap\[", body)
            if not m:
                break
            close = balanced(body, m.end() - 1, "[", "]")
            body = body[: m.start()] + "return replace_raw(" + body[m.end() : close] + ")" + body[close + 1 :]
        out.append(text[at : fn.end()] + body)
        at = end
    return "".join(out) + text[at:]


def group_base_words(text):
    """The user data words the source itself says are the first group of a dispatch the fork runs in parts: a line of
    its comments (`ud[r].c = USER_GROUP_BASE` or `= base_group`), or code adding one to the group id (`gid.x + ud[r].c`).
    A source whose comments name its user data words (`ud[r].c = tab0`) says which are the title's: a word named
    otherwise than a group base is kept. Empty when it says nothing: then the convention applies (no_group_base)."""
    found = set()
    for m in re.finditer(r"\b(\w+)\[(\d)\]\.([xyzw])\s*=\s*(?:USER_GROUP_BASE|base_group)\b", text):
        found.add((m.group(1), int(m.group(2)), m.group(3)))
    for g in re.finditer(r"\b(\w+)\s*:\s*SV_GroupID\b", text):
        for m in re.finditer(r"\b" + g.group(1) + r"\.x\s*\+\s*(\w+)\[(\d)\]\.([xyzw])(?![xyzw])", text):
            found.add((m.group(1), int(m.group(2)), m.group(3)))
    return found


def names_user_data(text):
    """Whether the source's comments name user data words (`ud[1].x = tab0`): then it states its own layout."""
    return bool(re.search(r"//[^\n]*\bud\[\d\]\.[xyzw]\s*=\s*\w+", text))


def no_group_base(text):
    """In a compute program only dwords 4 and 5 are the title's (its two tables). What the fork numbers after
    them is the first group of a dispatch it runs in parts, which this layer never does, and the byte shifts of
    its root views, which are zero here: zero, and no longer read past the root constants the translation declares.
    A source that names its group base word (group_base_words) has only that word and the shifts zeroed: a dword
    of its own between (a count index a root constant gives) is the title's and stays."""
    named = group_base_words(text)
    stated = bool(named) or names_user_data(text)

    def zero(line):
        head, sep, comment = line.partition("//")
        if stated:
            for name, row, col in named:
                head = re.sub(r"\b" + name + r"\[" + str(row) + r"\]\." + col + r"(?![xyzw])", "0u", head)
            head = re.sub(r"\bud\[1\]\.w(?![xyzw])(?=\s*>>)", "0u", head)
        else:
            head = re.sub(r"\bud\[(?:1\]\.[zw]|2\]\.[xyzw])(?![xyzw])", "0u", head)
        return head + sep + comment

    text = "\n".join(zero(l) for l in text.split("\n"))
    if not stated:
        text = re.sub(r"(uint4\s+\w+\s*=\s*)ud\[1u?\](?!\.)", r"\g<1>uint4(ud[1].xy, 0u, 0u)", text)
    # the block shrinks to the last row still read (at least two rows: the title's dwords begin at 4)
    declared = re.search(r"(register\(b0,\s*space0\)\s*\{[^}]*?uint4\s+ud)\[(\d+)\]", text)
    used = text[: declared.start()] + text[declared.end() :] if declared else text
    # (a source with the block declared once for each of its variants, `#ifdef` and `#else`, has the other
    # declarations too in this text: they are not reads, or the block would stay at the largest variant's size)
    used = re.sub(r"register\(b0,\s*space0\)\s*\{[^}]*?uint4\s+ud\[\d+\]", "", used)
    rows = [int(r) for line in used.split("\n") for r in re.findall(r"\bud\[(\d)\]", line.partition("//")[0])]
    if declared and rows and max(rows) + 1 < int(declared.group(2)):
        text = text[: declared.start(2)] + str(max(2, max(rows) + 1)) + text[declared.end(2) :]
    if re.search(r"^[^/\n]*\bud\[(?![01]\]|1\]\.[xy](?![xyzw]))", text.split("void main", 1)[-1], re.M):
        raise ValueError("a use of the user data this adapter does not know")
    return text


def structure_slots(text):
    """Which view heap slots show a structure: the fork marks them in its shifts, this layer in the strides
    (STRUCTURE_WORD of crates/victory-gpu/src/descriptor/host/view_words.rs)."""
    marked = re.compile(r"\bview_shifts\.Load<uint>\(slot \* 4\) == SHIFT_STRUCTURE\b")
    text = marked.sub("replace_strides.Load(min(slot, 2097151u) << 2u) == 0x20000000u", text)
    if re.search(r"==\s*SHIFT_STRUCTURE\b", text):
        raise ValueError("a test of the structure mark this adapter does not know")
    return text


def null_slots(text):
    """What an index past the title's view slots reads: the fork ends the title's slots with a null one at 606782
    (its 1,000,000 views less the 393,216 of its lists and two). In this layer's heap that slot is one of the lists'
    own, with whatever view was last made there, and a material without a texture (its handle is all ones) read it.
    Here the null slot is the last."""
    return re.sub(r"\b606782u\b", "999999u", text)


# The fork binds the host structures at t248.. and their instance arrays at u248..; here they start at 244
# (victory_shader::emit::sites::SLOT_RTAS).
STRIDES = """
ByteAddressBuffer replace_strides : register(t255, space1);
struct ReplaceStrides
{
    // the layer's dword holds the stride in its low 30 bits, above them what kind a typed view is
    uint Load(uint at) { return replace_strides.Load(at) & 0x3fffffffu; }
    template<typename T> T Load(uint at) { return (T)Load(at); }
};
"""

RT_MARKS = """
RWByteAddressBuffer replace_marks : register(u251, space1);
bool replace_finite(float v) { return (asuint(v) & 0x7fffffffu) < 0x7f800000u; }
RayDesc replace_sanitize_ray(RayDesc r)
{
    bool ok = replace_finite(r.Origin.x) && replace_finite(r.Origin.y) && replace_finite(r.Origin.z)
        && replace_finite(r.Direction.x) && replace_finite(r.Direction.y) && replace_finite(r.Direction.z)
        && replace_finite(r.TMin) && !(r.TMax != r.TMax);
    float tmin = max(r.TMin, 0.0f);
    if (!ok || tmin > r.TMax)
    {
        r.Origin = float3(0.0f, 0.0f, 0.0f);
        r.Direction = float3(0.0f, 0.0f, 1.0f);
        r.TMin = 1.0f;
        r.TMax = 0.0f;
    }
    else
    {
        r.TMin = tmin;
    }
    return r;
}
void replace_mark_bytes(uint slot, uint at, uint size)
{
    uint s = min(slot, 2097151u);
    uint2 m = replace_strides.Load2(8388608u + (s << 3u));
    if (m.x != 0u && m.x <= 262144u)
    {
        uint base = m.x - 1u;
        uint first = base + ((m.y + at) >> 16u);
        if (first < 262144u) { replace_marks.Store(first << 2u, 1u); }
        uint last = base + ((m.y + at + (size > 0u ? size - 1u : 0u)) >> 16u);
        if (last != first && last < 262144u) { replace_marks.Store(last << 2u, 1u); }
    }
}
void replace_mark_elem(uint slot, uint idx)
{
    uint s = min(slot, 2097151u);
    uint elem = replace_strides.Load(s << 2u) & 0x3fffffffu;
    if (elem != 0u) { replace_mark_bytes(s, idx * elem, elem); }
}
struct ReplaceRwRaw
{
    uint s;
    uint Load(uint at) { RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; return b.Load(at); }
    uint2 Load2(uint at) { RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; return b.Load2(at); }
    uint3 Load3(uint at) { RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; return b.Load3(at); }
    uint4 Load4(uint at) { RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; return b.Load4(at); }
    template<typename T> T Load(uint at) { RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; return b.Load<T>(at); }
    void Store(uint at, uint v) { replace_mark_bytes(s, at, 4u); RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; b.Store(at, v); }
    void Store2(uint at, uint2 v) { replace_mark_bytes(s, at, 8u); RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; b.Store2(at, v); }
    void Store3(uint at, uint3 v) { replace_mark_bytes(s, at, 12u); RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; b.Store3(at, v); }
    void Store4(uint at, uint4 v) { replace_mark_bytes(s, at, 16u); RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; b.Store4(at, v); }
    template<typename T> void Store(uint at, T v) { replace_mark_bytes(s, at, sizeof(T)); RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; b.Store<T>(at, v); }
    void InterlockedAdd(uint at, uint v) { replace_mark_bytes(s, at, 4u); RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; b.InterlockedAdd(at, v); }
    void InterlockedAdd(uint at, uint v, out uint o) { replace_mark_bytes(s, at, 4u); RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; b.InterlockedAdd(at, v, o); }
    void InterlockedAnd(uint at, uint v) { replace_mark_bytes(s, at, 4u); RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; b.InterlockedAnd(at, v); }
    void InterlockedAnd(uint at, uint v, out uint o) { replace_mark_bytes(s, at, 4u); RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; b.InterlockedAnd(at, v, o); }
    void InterlockedOr(uint at, uint v) { replace_mark_bytes(s, at, 4u); RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; b.InterlockedOr(at, v); }
    void InterlockedOr(uint at, uint v, out uint o) { replace_mark_bytes(s, at, 4u); RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; b.InterlockedOr(at, v, o); }
    void InterlockedXor(uint at, uint v) { replace_mark_bytes(s, at, 4u); RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; b.InterlockedXor(at, v); }
    void InterlockedXor(uint at, uint v, out uint o) { replace_mark_bytes(s, at, 4u); RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; b.InterlockedXor(at, v, o); }
    void InterlockedMin(uint at, uint v) { replace_mark_bytes(s, at, 4u); RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; b.InterlockedMin(at, v); }
    void InterlockedMin(uint at, uint v, out uint o) { replace_mark_bytes(s, at, 4u); RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; b.InterlockedMin(at, v, o); }
    void InterlockedMax(uint at, uint v) { replace_mark_bytes(s, at, 4u); RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; b.InterlockedMax(at, v); }
    void InterlockedMax(uint at, uint v, out uint o) { replace_mark_bytes(s, at, 4u); RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; b.InterlockedMax(at, v, o); }
    void InterlockedExchange(uint at, uint v, out uint o) { replace_mark_bytes(s, at, 4u); RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; b.InterlockedExchange(at, v, o); }
    void InterlockedCompareStore(uint at, uint cmp, uint v) { replace_mark_bytes(s, at, 4u); RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; b.InterlockedCompareStore(at, cmp, v); }
    void InterlockedCompareExchange(uint at, uint cmp, uint v, out uint o) { replace_mark_bytes(s, at, 4u); RWByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(s)]; b.InterlockedCompareExchange(at, cmp, v, o); }
};
ReplaceRwRaw replace_rw_raw(uint slot) { ReplaceRwRaw r; r.s = slot; return r; }
"""


def wrap_rw_raw(text):
    """Wrap heap RWByteAddressBuffer helpers and locals in ReplaceRwRaw for RT store marks."""
    # Helper functions: RWByteAddressBuffer fn(uint i) { RWByteAddressBuffer r = ResourceDescriptorHeap[(NonUniformResourceIndex()i)]; return r; }
    text = re.sub(
        r"\bRWByteAddressBuffer(\s+\w+\s*\(\s*uint\s+(\w+)\s*\)\s*\{)\s*RWByteAddressBuffer\s+\w+\s*=\s*ResourceDescriptorHeap\[(?:NonUniformResourceIndex\()?\2\)?\]\s*;\s*return\s+\w+\s*;\s*\}",
        r"ReplaceRwRaw\1 return replace_rw_raw(\2); }",
        text,
    )
    # Single-statement helper returning ResourceDescriptorHeap[...]
    pattern = re.compile(r"\bRWByteAddressBuffer(\s+\w+\s*\([^)]*\)\s*\{\s*)return\s+ResourceDescriptorHeap\[")
    while True:
        m = pattern.search(text)
        if not m:
            break
        close = balanced(text, m.end() - 1, "[", "]")
        index = text[m.end() : close]
        text = text[: m.start()] + "ReplaceRwRaw" + m.group(1) + "return replace_rw_raw(" + index + ")" + text[close + 1 :]
    # Direct locals from ResourceDescriptorHeap[...]
    pattern = re.compile(r"\bRWByteAddressBuffer(\s+\w+\s*=\s*)ResourceDescriptorHeap\[")
    while True:
        m = pattern.search(text)
        if not m:
            break
        close = balanced(text, m.end() - 1, "[", "]")
        index = text[m.end() : close]
        text = text[: m.start()] + "ReplaceRwRaw" + m.group(1) + "replace_rw_raw(" + index + ")" + text[close + 1 :]
    # Locals assigned from wrapped helpers (exclude register-bound declarations with `:`)
    text = re.sub(r"(?<![\w])RWByteAddressBuffer(\s+\w+\s*=)", r"ReplaceRwRaw\1", text)
    return text


def mark_rw_buffers(text):
    """Instrument RWBuffer<float4> element stores in RT shaders with replace_mark_elem."""
    # 1. Track locals: `RWBuffer<float4> var = fn(slot_expr);` -> save slot in `uint _rm_var = slot_expr;`
    local_vars = set()
    lines = text.split("\n")
    out = []
    local_decl = re.compile(r"^(\s*)RWBuffer<[^>]+>\s+(\w+)\s*=\s*(\w+)\(")
    for line in lines:
        m = local_decl.match(line)
        if m:
            indent, var, fn = m.group(1), m.group(2), m.group(3)
            open_p = m.end() - 1
            try:
                close_p = balanced(line, open_p, "(", ")")
                slot_expr = line[open_p + 1 : close_p]
                local_vars.add(var)
                out.append(f"{indent}uint _rm_{var} = ({slot_expr});")
                out.append(line)
                continue
            except ValueError:
                pass
        out.append(line)
    text = "\n".join(out)
    # 2. Instrument statements: `fn(slot)[idx] = rhs;` or `var[idx] = rhs;`
    lines = text.split("\n")
    out = []
    direct_call = re.compile(r"^(\s*)(heap_(?:rwbuf|RWBuffer\w*))\(")
    var_store = re.compile(r"^(\s*)(\w+)\[")
    for line in lines:
        m = direct_call.match(line)
        if m and "=" in line:
            indent, fn = m.group(1), m.group(2)
            open_p = m.end() - 1
            try:
                close_p = balanced(line, open_p, "(", ")")
                if close_p + 1 < len(line) and line[close_p + 1] == "[":
                    close_b = balanced(line, close_p + 1, "[", "]")
                    rest = line[close_b + 1 :]
                    if re.match(r"^\s*=(?!=)", rest):
                        slot_expr = line[open_p + 1 : close_p]
                        idx_expr = line[close_p + 2 : close_b]
                        rhs = rest.split("=", 1)[1].strip()
                        out.append(f"{indent}{{ uint _rm_s = ({slot_expr}); uint _rm_i = ({idx_expr}); replace_mark_elem(_rm_s, _rm_i); {fn}(_rm_s)[_rm_i] = {rhs} }}")
                        continue
            except ValueError:
                pass
        if local_vars:
            m2 = var_store.match(line)
            if m2 and m2.group(2) in local_vars and "=" in line:
                indent, var = m2.group(1), m2.group(2)
                open_b = m2.end() - 1
                try:
                    close_b = balanced(line, open_b, "[", "]")
                    rest = line[close_b + 1 :]
                    if re.match(r"^\s*=(?!=)", rest):
                        idx_expr = line[open_b + 1 : close_b]
                        rhs = rest.split("=", 1)[1].strip()
                        out.append(f"{indent}{{ uint _rm_i = ({idx_expr}); replace_mark_elem(_rm_{var}, _rm_i); {var}[_rm_i] = {rhs} }}")
                        continue
                except ValueError:
                    pass
        out.append(line)
    return "\n".join(out)


def sanitize_rt_traces(text):
    """Add RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES (#3765) and reject non-finite rays / clamp tmin (#1482)."""
    pattern = re.compile(r"\.TraceRayInline\(")
    out = []
    pos = 0
    while True:
        m = pattern.search(text, pos)
        if not m:
            out.append(text[pos:])
            break
        open_p = m.end() - 1
        close_p = balanced(text, open_p, "(", ")")
        args_str = text[open_p + 1 : close_p]
        # Split top-level comma-separated arguments (4 args: as, flags, mask, ray)
        args, depth, start = [], 0, 0
        for i, ch in enumerate(args_str):
            if ch in "([<":
                depth += 1
            elif ch in ")]>":
                depth -= 1
            elif ch == "," and depth == 0:
                args.append(args_str[start:i].strip())
                start = i + 1
        args.append(args_str[start:].strip())
        if len(args) == 4:
            as_arg, flags_arg, mask_arg, ray_arg = args
            new_flags = f"(((({flags_arg}) & 256u) == 0u) ? (({flags_arg}) | 512u) : ({flags_arg}))"
            new_call = f".TraceRayInline({as_arg}, {new_flags}, {mask_arg}, replace_sanitize_ray({ray_arg}))"
            out.append(text[pos : m.start()] + new_call)
        else:
            out.append(text[pos : close_p + 1])
        pos = close_p + 1
    return "".join(out)


def keep_rt_marks_binding(text):
    """Keep u251/t255 alive in PSV0 even for RT shaders with zero buffer UAV stores."""
    m = re.search(r"(void\s+main\s*\([^)]*\)\s*\{)", text)
    if not m:
        return text
    guard = "\n    if (replace_strides.Load(0u) == 0xffffffffu) { replace_marks.Store(0u, 0u); }\n"
    return text[: m.end()] + guard + text[m.end() :]


def rt_registers(text):
    """The ray-tracing programs' own bindings: the structures and positions moved to ours, the strides masked."""
    text = re.sub(r"register\(([tu])(248|249|250|251),(\s*)space1\)",
                  lambda m: f"register({m.group(1)}{int(m.group(2)) - 4},{m.group(3)}space1)", text)
    strides = re.findall(r"^ByteAddressBuffer\s+(\w+)\s*:\s*register\(t255,\s*space1\);", text, re.M)
    text = re.sub(r"^ByteAddressBuffer\s+\w+\s*:\s*register\(t255,\s*space1\);.*$", "", text, flags=re.M)
    return text, strides



def sidecar(text):
    """The rows of a sidecar file of numbers and words, without comments, blank lines and `shift` lines."""
    rows = []
    for line in text.split("\n"):
        words = line.split("#")[0].split()
        if words and words[0] != "shift":
            rows.append(words)
    return rows


def native_bindings(text, sidecars):
    """The fork binds some programs' resources natively: root constant buffers b128.. and raw views t128.. (space1),
    table textures, buffers and unordered views t0.. and u0.. (space2), the places of each in a sidecar file
    (`.cbvs`, `.srvs`, `.tsrvs`, `.tuavs`: <register> <table> <entry> ...; table 0 and 1 are the user data dwords 4 and
    5, an entry a descriptor of 32 bytes of its table). This layer has the view heap only: each is declared as a
    static of the same type and made at the top of main from the heap slot of its table entry (the lists are the
    identity here: slot = (table + 32 * entry) >> 5), a constant buffer as rows read through its view."""
    if not any(sidecars.values()):
        return text
    if "ud[1].x = tab0" not in text or "ud[1].y = tab1" not in text:
        raise ValueError("a native binding list whose tables are not stated as ud[1].x = tab0, ud[1].y = tab1")
    where = {}
    for kind, spaces in (("cbvs", "b1"), ("srvs", "t1"), ("tsrvs", "t2"), ("tuavs", "u2")):
        for words in sidecar(sidecars.get(kind, "")):
            reg, table, entry = int(words[0]), int(words[1]), int(words[2])
            if table not in (0, 1):
                raise ValueError("a native binding in a table this adapter does not know")
            where[(spaces[0], reg, int(spaces[1]))] = (table, entry)
    init = []

    def slot(table, entry):
        return f"min((ud[1].{'xy'[table]} + {entry}u * 32u) >> 5u, 999999u)"

    def constants(m):
        key = ("b", int(m.group(2)), 1)
        if key not in where:
            raise ValueError("a native constant buffer without a place: " + m.group(0)[:80])
        name = m.group(3)
        init.append(f"    {name}.s = {slot(*where.pop(key))};")
        return f"static ReplaceCbvRows {name};"

    text = re.sub(r"cbuffer\s+(\w+)\s*:\s*register\(b(\d+),\s*space1\)\s*\{\s*uint4\s+(\w+)\[\d+\];\s*\};?", constants, text)

    def view(m):
        kind, reg, space = m.group(3), int(m.group(4)), int(m.group(5))
        key = (kind, reg, space)
        if key not in where:
            return m.group(0)  # (the layer's own registers, and what is not native, are for the checks that follow)
        typ, name = m.group(1).strip(), m.group(2)
        at = slot(*where.pop(key))
        if typ == "ByteAddressBuffer":
            init.append(f"    {name} = replace_raw({at});")
            return f"static ReplaceRaw {name};"
        init.append(f"    {name} = ResourceDescriptorHeap[{at}];")
        return f"static {typ} {name};"

    text = re.sub(r"^([\w<>, ]+?)\s+(\w+)\s*:\s*register\(([tu])(\d+),\s*space([12])\);", view, text, flags=re.M)
    if where:
        raise ValueError("a native binding the source does not declare: " + str(sorted(where)[:3]))
    m = re.search(r"void\s+main\s*\([^)]*\)\s*\{", text)
    if not m:
        raise ValueError("no main to make the native bindings in")
    return text[: m.end()] + "\n" + "\n".join(init) + "\n" + text[m.end() :]


def sampler_sidecar(text):
    """The immediate samplers the source declares, one line each for the layer's check (replace.rs `samplers_agree`):
    `<n> compare|plain [words <w0> <w1> <w2> <w3>] [hints...]`. A comparison sampler is the type
    `SamplerComparisonState`. The four console words are those the source's comment gives after the declaration
    (`// 0x92, 0x00c00000, 0x14500000, 0`), where it gives them; the hints are the words `point`, `linear`,
    `trilinear` of a comment that describes the sampler instead. Sources do not carry the order the translation
    declares them in, only the register numbers: the layer compares each register's sampler with these."""
    rows = []
    for m in re.finditer(r"\b(SamplerComparisonState|SamplerState)\s+\w+\s*:\s*register\(s(\d+),\s*space0\)\s*;[ \t]*(//[^\n]*)?", text):
        kind = "compare" if m.group(1) == "SamplerComparisonState" else "plain"
        comment = m.group(3) or ""
        row = f"{m.group(2)} {kind}"
        hexes = re.search(r"(0x[0-9a-fA-F]+|\b0\b)\s*,\s*(0x[0-9a-fA-F]+|\b0\b)\s*,\s*(0x[0-9a-fA-F]+|\b0\b)\s*,\s*(0x[0-9a-fA-F]+|\b0\b)", comment)
        if hexes:
            row += " words " + " ".join(f"{int(w, 16):x}" for w in hexes.groups())
        else:
            row += "".join(" " + h for h in ("trilinear", "linear", "point") if re.search(r"\b" + h + r"\b", comment))[:40]
        rows.append(row)
    return "\n".join(rows) + ("\n" if rows else "")


def adapt(text, stage, rt=False, sidecars=None):
    text = native_bindings(text, sidecars or {})
    lists = re.findall(r"^ByteAddressBuffer\s+(\w+)\s*:\s*register\(t252,\s*space1\);", text, re.M)
    shifts = re.findall(r"^ByteAddressBuffer\s+(\w+)\s*:\s*register\(t253,\s*space1\);", text, re.M)
    text = re.sub(r"^ByteAddressBuffer\s+\w+\s*:\s*register\(t25[23],\s*space1\);.*$", "", text, flags=re.M)
    strides = []
    if rt:
        text, strides = rt_registers(structure_slots(text))
    known = r"register\((?:t24[4-7]|u24[4-7]|u252|u254),\s*space1\)"
    others = re.finditer(r"register\((?![bs]\d)[a-z]\d+[^)]*\)", text)
    # (a root view of the title's own, register = its root parameter in space1: the layer declares it, or refuses the
    # file at the program's first use, where it says so)
    root_view = r"register\([tu]\d{1,2},\s*space1\)"
    other = next((m for m in others if not (rt and re.fullmatch(known, m.group(0)))
                  and not (not rt and re.fullmatch(root_view, m.group(0)) and int(re.search(r"\d+", m.group(0)).group(0)) < 64)), None)
    if other:
        raise ValueError("a binding this adapter does not know: " + other.group(0))
    text = wrap_raw(mark_constants(null_slots(text)))
    if rt:
        text = keep_rt_marks_binding(sanitize_rt_traces(mark_rw_buffers(wrap_rw_raw(text))))
    # (a ray-tracing program's user data is the fork's, laid out by its .userdata file, which has no group base)
    if stage == "compute" and not rt:
        text = no_group_base(text)
    head = PRELUDE
    head += "".join(f"static ReplaceTableLists {n};\n" for n in lists)
    head += "".join(f"static ReplaceViewShifts {n};\n" for n in shifts)
    if strides or rt:
        head += STRIDES + "".join(f"static ReplaceStrides {n};\n" for n in strides)
    if rt:
        head += RT_MARKS
    # after the leading comment, before the first declaration
    at = re.search(r"^(?!\s*//|\s*$)", text, re.M).start()
    return text[:at] + head + text[at:]


def dxc():
    if os.environ.get("DXC"):
        return os.environ["DXC"]
    kits = sorted(pathlib.Path(r"C:\Program Files (x86)\Windows Kits\10\bin").glob("10.*/x64/dxc.exe"))
    return str(kits[-1]) if kits else "dxc"


def main():
    if len(sys.argv) > 1:
        root = pathlib.Path(sys.argv[1])
    elif os.environ.get("VICTORY_TITLE_DIR"):
        root = pathlib.Path(os.environ["VICTORY_TITLE_DIR"]).parent / "shaders-replace"
    else:
        sys.exit("give the shaders' folder, or set VICTORY_TITLE_DIR")
    repo = pathlib.Path(__file__).resolve().parents[1]
    if repo in root.resolve().parents or root.resolve() == repo:
        sys.exit("the sources are title-derived: the folder must be outside the repository")
    compiler, made, failed = dxc(), 0, []
    for group in GROUPS:
        sources = sorted((root / "src" / group).glob("*.hlsl"))
        out, text_dir = root / "out" / group, root / "out" / "hlsl"
        out.mkdir(parents=True, exist_ok=True)
        text_dir.mkdir(parents=True, exist_ok=True)
        for source in sources:
            stage = source.stem.split(".")[-1]
            target = out / (source.stem + ".dxil")
            part = target.with_suffix(".dxil.part")
            part.unlink(missing_ok=True)
            try:
                text = source.read_text(encoding="utf-8")
                # an include beside the source is put in place, so that it is adapted with it
                for _ in range(4):
                    text = re.sub(r'^#include "([\w.]+)"[^\n]*$',
                                  lambda m: (source.parent / m.group(1)).read_text(encoding="utf-8"), text, flags=re.M)
                beside = {k: source.with_suffix("." + k).read_text(encoding="utf-8")
                          for k in ("cbvs", "srvs", "tsrvs", "tuavs") if source.with_suffix("." + k).exists()}
                text = adapt(text, stage, group == "rt", beside)
            except ValueError as why:
                failed.append(f"{source.name}: {why}")
                continue
            adapted = text_dir / source.name
            adapted.write_text(text, encoding="utf-8")
            run = subprocess.run(
                [compiler, "-nologo", "-T", STAGES[stage], "-E", "main", "-HV", "2021", "-O3", "-Qstrip_reflect",
                 str(adapted), "-Fo", str(part)],
                capture_output=True, text=True, errors="replace")
            if run.returncode:
                part.unlink(missing_ok=True)
                failed.append(f"{source.name}: {run.stderr[:1500]}")
            elif not part.is_file():
                failed.append(f"{source.name}: the compiler returned success without an output file")
            else:
                # Keep the previous usable shader when adaptation or compilation fails.
                part.replace(target)
                made += 1
                # the user data block it declares, for the layer's check
                block = re.search(r"cbuffer\s+\w+\s*:\s*register\(b0,\s*space0\)\s*\{[^}]*?(?:uint4|float4)\s+\w+\[(\d+)\]", text)
                target.with_suffix(".dwords").write_text(str(4 * int(block.group(1))) if block else "0")
                if group != "rt":
                    target.with_suffix(".samplers").write_text(sampler_sidecar(text))
                # what the layer binds for it beyond the translation's interface
                for extra in (".views", ".userdata", ".interface"):
                    beside = source.with_suffix(extra)
                    if beside.exists():
                        shutil.copyfile(beside, target.with_suffix(extra))
    print(f"{made} replacement shaders compiled into {root / 'out'}")
    for f in failed:
        print("FAILED", f)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()

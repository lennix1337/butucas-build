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
};
ReplaceRaw replace_raw(uint slot) { ReplaceRaw r; r.s = slot; return r; }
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


def mark_constants(text):
    """min(<c> ? <heap view> : e, <null>) picks, in the fork, where constants are read: here the slot e, marked."""
    heap = r"(?:606783u|HEAP_VIEW_SLOT)"
    while True:
        m = re.search(r"\?\s*" + heap + r"\s*:\s*", text)
        if not m:
            return text
        # the enclosing min( ... , null)
        start = None
        at = 0
        for call in re.finditer(r"\bmin\(", text[: m.start()]):
            if balanced(text, call.end() - 1, "(", ")") > m.start():
                start, at = call.start(), call.end() - 1
        if start is None:
            raise ValueError("a heap view pick outside a min: " + text[m.start() - 60 : m.end() + 40])
        end = balanced(text, at, "(", ")")
        rest = text[m.end() : end]
        # rest: "e, 999999u" or "e), 999999u" when the choice is parenthesised
        slot = re.match(r"\s*([A-Za-z_][\w.]*)\s*\)*\s*,\s*(?:999999u|NULL_SLOT)\s*$", rest)
        if not slot:
            raise ValueError("a heap view pick of an unknown shape: " + text[start : end + 1])
        text = text[:start] + f"(min({slot.group(1)}, 999999u) | 0x80000000u)" + text[end + 1 :]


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
    return re.sub(r"(?<![\w])ByteAddressBuffer(?=\s+\w+\s*[(),;=])", "ReplaceRaw", text)


def no_group_base(text):
    """In a compute program only dwords 4 and 5 are the title's (its two tables). What the fork numbers after
    them is the first group of a dispatch it runs in parts, which this layer never does: zero, and no longer
    read past the root constants the translation declares."""
    def code(line):
        head, sep, comment = line.partition("//")
        return re.sub(r"\bud\[(?:1\]\.[zw]|2\]\.[xyzw])(?![xyzw])", "0u", head) + sep + comment

    text = "\n".join(code(l) for l in text.split("\n"))
    text = re.sub(r"(uint4\s+\w+\s*=\s*)ud\[1u?\](?!\.)", r"\g<1>uint4(ud[1].xy, 0u, 0u)", text)
    text = re.sub(r"(register\(b0,\s*space0\)\s*\{[^}]*?uint4\s+ud)\[3\]", r"\g<1>[2]", text)
    if re.search(r"^[^/\n]*\bud\[(?![01]\]|1\]\.[xy](?![xyzw]))", text.split("void main", 1)[-1], re.M):
        raise ValueError("a use of the user data this adapter does not know")
    return text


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


def adapt(text, stage, rt=False):
    lists = re.findall(r"^ByteAddressBuffer\s+(\w+)\s*:\s*register\(t252,\s*space1\);", text, re.M)
    shifts = re.findall(r"^ByteAddressBuffer\s+(\w+)\s*:\s*register\(t253,\s*space1\);", text, re.M)
    text = re.sub(r"^ByteAddressBuffer\s+\w+\s*:\s*register\(t25[23],\s*space1\);.*$", "", text, flags=re.M)
    strides = []
    if rt:
        text, strides = rt_registers(text)
    known = r"register\((?:t24[4-7]|u24[4-7]|u252|u254),\s*space1\)"
    others = re.finditer(r"register\((?![bs]\d)[a-z]\d+[^)]*\)", text)
    other = next((m for m in others if not (rt and re.fullmatch(known, m.group(0)))), None)
    if other:
        raise ValueError("a binding this adapter does not know: " + other.group(0))
    text = wrap_raw(mark_constants(text))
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
                text = re.sub(r'^#include "([\w.]+)"[^\n]*$', lambda m: (source.parent / m.group(1)).read_text(encoding="utf-8"),
                              text, flags=re.M)
                text = adapt(text, stage, group == "rt")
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

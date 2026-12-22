#!/usr/bin/env python3
"""Write lib/wgpu/wgpu.rhom from wgpu-native's headers.

    python3 tools/bind_wgpu.py <include dir> lib/wgpu/wgpu.rhom [<check dir>]

<include dir> holds webgpu/webgpu.h and webgpu/wgpu.h: the `include`
directory of nixpkgs' wgpu-native.dev. With <check dir>, also write
sizes.c and sizes.rhom there: each prints the size of every struct, one as
C has it and one as Rhom has it, and the two outputs should be the same.

This stands in for `rhom bind`, which is not built. It reads these two
headers and no others.
"""
import re, sys

HEAD = """// WebGPU, the C interface to the graphics card, as a Rhom module: all of
// webgpu.h and wgpu.h from wgpu-native 27. Another file says `import wgpu`
// and then calls `wgpu.wgpuCreateInstance(...)`.
//
// The names and the numbers are C's own, so WebGPU's documentation applies
// as it is written. This is how C's types are written here:
//
//   - A handle (WGPUDevice, WGPUTexture, ...) is a `ptr<void>`.
//   - An enum or a WGPUBool is a `u32`; flags and sizes are `u64`.
//   - A descriptor is a struct, and is given where C wants a pointer to one.
//     Give `none` for a pointer that C lets be null.
//   - Every field has a default, so a struct is made by naming the fields
//     that matter: `WGPUExtent3D(width: 256, height: 256)`. The default is
//     nothing (0, `none`), or the WebGPU standard's own where that is
//     something else, such as a `count` of 1 in WGPUMultisampleState.
//   - `nextInChain` takes `none`, or a struct that starts with a
//     WGPUChainedStruct, as in `WGPUShaderSourceWGSL(code: wgpu_view(text))`.
//     Such a struct's `chain` says by default which struct it is.
//   - Text is a WGPUStringView: `wgpu_view("words")` makes one. Text that
//     C gives to a callback is a WGPUStringViewFromC, which `wgpu_text`
//     turns into a str. These two functions and that struct are the only
//     names here that webgpu.h does not have.
//   - Where C fills in a struct (wgpuSurfaceGetCapabilities,
//     wgpuSurfaceGetCurrentTexture, ...) give memory from `alloc` and read
//     it with `read_struct`: a struct value is copied on its way to C, so
//     what C writes into the copy is not seen.
//   - Where C wants several handles (wgpuQueueSubmit) give memory from
//     `alloc` that holds them, written with `write_ptr`.
//
// This file is written by tools/bind_wgpu.py: change that, not this.
//
// A constant or a function here costs nothing until a program mentions it.
//
// `nix develop` puts wgpu-native where `lib` finds it (RHOM_LIBRARY_PATH).

lib wgpu = "wgpu_native"

pub fn wgpu_view(text) {
    "The WGPUStringView of a str. `none` gives the view of no text."
    WGPUStringView(text, WGPU_STRLEN)
}

pub fn wgpu_text(view) {
    "The str of a WGPUStringViewFromC, which a callback is given."
    if view.data == none { "" } else { read_text(view.data, view.length) }
}

pub let WGPU_ARRAY_LAYER_COUNT_UNDEFINED = 4294967295
pub let WGPU_COPY_STRIDE_UNDEFINED = 4294967295
pub let WGPU_DEPTH_SLICE_UNDEFINED = 4294967295
pub let WGPU_MIP_LEVEL_COUNT_UNDEFINED = 4294967295
pub let WGPU_QUERY_SET_INDEX_UNDEFINED = 4294967295
pub let WGPU_WHOLE_MAP_SIZE = -1    // SIZE_MAX: every bit set
pub let WGPU_WHOLE_SIZE = -1        // UINT64_MAX
pub let WGPU_STRLEN = -1            // SIZE_MAX: the text ends at its zero byte

"""
H = sys.argv[1].rstrip("/") + "/webgpu/"
def strip(text):
    text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
    text = re.sub(r"//[^\n]*", "", text)
    return text
src = strip(open(H + "webgpu.h").read()) + "\n" + strip(open(H + "wgpu.h").read())
src = src.replace("WGPU_NULLABLE", "").replace("WGPU_STRUCTURE_ATTRIBUTE", "").replace("WGPU_FUNCTION_ATTRIBUTE", "").replace("WGPU_ENUM_ATTRIBUTE","").replace("WGPU_OBJECT_ATTRIBUTE","")
# Words that Rhom keeps for itself, which a field or a parameter cannot be called.
kw = set("let var fn if else match while loop for in break continue return true false none struct import pub extern lib from as".split())
def safe(n):
    return n + "_" if n in kw else n

handles = set(re.findall(r"typedef struct \w+\* (\w+)\s*;", src))
enums = {}
for name, body in re.findall(r"typedef enum (\w+)\s*\{(.*?)\}", src, flags=re.S):
    items = []
    for line in body.split(","):
        m = re.match(r"\s*(\w+)\s*=\s*(.+?)\s*$", line.strip(), flags=re.S)
        if m: items.append((m.group(1), m.group(2)))
    enums[name] = items
flagtypes = dict((n, t) for t, n in re.findall(r"typedef (WGPUFlags|uint64_t|uint32_t|WGPUBool) (\w+)\s*;", src))
flagvals = re.findall(r"static const (\w+) (\w+) = ([^;]+);", src)
callbacks = {}
for name, args in re.findall(r"typedef void \(\*(\w+)\)\((.*?)\)\s*;", src, flags=re.S):
    callbacks[name] = args
structs = []
for name, body in re.findall(r"typedef struct (\w+)\s*\{(.*?)\}\s*\w+\s*;", src, flags=re.S):
    fields = [f.strip() for f in body.split(";") if f.strip()]
    structs.append((name, fields))
structnames = [s[0] for s in structs]
funcs = re.findall(r"(?:WGPU_EXPORT\s+)?\n?([\w ]+?[\w\*]+)\s+(wgpu\w+)\((.*?)\)\s*;", src, flags=re.S)

PRIM = {"uint8_t":"u8","uint16_t":"u16","uint32_t":"u32","uint64_t":"u64","int8_t":"i8","int16_t":"i16","int32_t":"i32","int64_t":"i64","size_t":"u64","float":"f32","double":"f64","WGPUBool":"u32","WGPUFlags":"u64","WGPUSubmissionIndex":"u64","int":"i32","char":"i8"}
done = set()
OUT = {"WGPUStringView"}  # replaced below
def ctype(t, given):
    """C type text -> Rhom type. `given` is false for what C hands to a callback."""
    t = " ".join(t.replace("struct ", "").split())
    stars = t.count("*")
    base = t.replace("*", "").replace("const", "").strip()
    if stars:
        if base == "char" and stars == 1: return "cstr"
        if stars == 1 and base in done and base not in ("WGPUChainedStruct", "WGPUChainedStructOut"): return "ptr<%s>" % base
        return "ptr<void>"
    if base in PRIM: return PRIM[base]
    if base in enums: return "u32"
    if base in flagtypes: return PRIM[flagtypes[base]]
    if base in handles: return "ptr<void>"
    if base in callbacks: return cbtype(base)
    if base == "WGPUStringView" and not given: return "WGPUStringViewFromC"
    if base in structnames: return base
    if base == "void": return None
    raise Exception("unknown type: [%s]" % t)
def split(decl):
    decl = " ".join(decl.split())
    m = re.match(r"(.*?)(\w+)$", decl)
    return m.group(1).strip(), m.group(2)
def cbtype(name):
    ps = []
    for a in callbacks[name].split(","):
        t, n = split(a)
        ps.append("%s: %s" % (safe(n), ctype(t, False)))
    return "fn(" + ", ".join(ps) + ")"

# What a field holds when it is not given: nothing (0, none), except where
# the WebGPU standard's own default is something else.
STANDARD = {
    ("WGPUStringView", "length"): "-1",                         # WGPU_STRLEN
    ("WGPUExtent3D", "height"): "1",
    ("WGPUExtent3D", "depthOrArrayLayers"): "1",
    ("WGPUTextureDescriptor", "mipLevelCount"): "1",
    ("WGPUTextureDescriptor", "sampleCount"): "1",
    ("WGPUTextureViewDescriptor", "mipLevelCount"): "4294967295",    # WGPU_MIP_LEVEL_COUNT_UNDEFINED
    ("WGPUTextureViewDescriptor", "arrayLayerCount"): "4294967295",  # WGPU_ARRAY_LAYER_COUNT_UNDEFINED
    ("WGPURenderPassColorAttachment", "depthSlice"): "4294967295",   # WGPU_DEPTH_SLICE_UNDEFINED
    ("WGPUTexelCopyBufferLayout", "bytesPerRow"): "4294967295",      # WGPU_COPY_STRIDE_UNDEFINED
    ("WGPUTexelCopyBufferLayout", "rowsPerImage"): "4294967295",
    ("WGPUBindGroupEntry", "size"): "-1",                       # WGPU_WHOLE_SIZE
    ("WGPUMultisampleState", "count"): "1",
    ("WGPUMultisampleState", "mask"): "4294967295",
    ("WGPUColorTargetState", "writeMask"): "15",                # WGPUColorWriteMask_All
    ("WGPUDepthStencilState", "stencilReadMask"): "4294967295",
    ("WGPUDepthStencilState", "stencilWriteMask"): "4294967295",
    ("WGPUSamplerDescriptor", "lodMaxClamp"): "32.0",
    ("WGPUSamplerDescriptor", "maxAnisotropy"): "1",
}
stypes = dict(n_v for items in enums.values() for n_v in items if n_v[0].startswith("WGPUSType_"))
def default(struct, field, rhom):
    if (struct, field) in STANDARD: return STANDARD[(struct, field)]
    # A struct that goes in a chain says which struct it is.
    if field == "chain" and "WGPUSType_" + struct[4:] in stypes: return "WGPUChainedStruct(sType: %d)" % int(stypes["WGPUSType_" + struct[4:]], 0)
    if rhom in ("f32", "f64"): return "0.0"
    if rhom[0] in "ui" and rhom[1:].isdigit(): return "0"
    if rhom == "cstr" or rhom.startswith("ptr<") or rhom.startswith("fn("): return "none"
    return rhom + "()"

out = []
sizes = []
out.append("// Flags, which are added together, and the values of each enum.\n")
known = {}
for t, n, v in flagvals:
    known[n] = eval(v, {}, known)
    out.append("pub let %s = %d" % (n, known[n]))
out.append("")
for name, items in enums.items():
    seen = {}
    lines = []
    for n, v in items:
        if "Force32" in n: continue
        try: val = int(v, 0)
        except ValueError:
            val = eval(v.replace("|", " | "), {}, seen)
        seen[n] = val
        lines.append("pub let %s = %d" % (n, val))
    out += lines + [""]
out.append("// Structs.\n")
for name, fields in structs:
    fs = []
    for f in fields:
        t, n = split(f)
        fs.append("%s: %s = %s" % (safe(n), ctype(t, True), default(name, n, ctype(t, True))))
    done.add(name)
    one = "pub struct %s { %s }" % (name, ", ".join(fs))
    if len(one) > 110:
        one = "pub struct %s {\n    %s\n}" % (name, ",\n    ".join(fs))
    out.append(one)
    sizes.append(name)
    if name == "WGPUStringView":
        out.append("pub struct WGPUStringViewFromC { data: ptr<void> = none, length: u64 = 0 }")
out.append("\n// Functions.\n")
for ret, name, args in funcs:
    if name == "wgpuGetProcAddress": continue
    ps = []
    if args.strip() != "void":
        for a in args.split(","):
            t, n = split(a)
            ps.append("%s: %s" % (safe(n), ctype(t, True)))
    r = ctype(ret.replace("WGPU_EXPORT", ""), True)
    one = "pub extern fn %s(%s)%s from wgpu" % (name, ", ".join(ps), " -> " + r if r else "")
    out.append(one)
open(sys.argv[2], "w").write(HEAD + "\n".join(out) + "\n")
if len(sys.argv) > 3:
    c = ['#include <stdio.h>', '#include "webgpu/webgpu.h"', '#include "webgpu/wgpu.h"', 'int main(void) {']
    r = []
    for s in sizes:
        c.append('    printf("%s %%zu\\n", sizeof(%s));' % (s, s))
        r.append('print("%s", size_of(wgpu.%s))' % (s, s))
    c.append("    return 0;\n}")
    open(sys.argv[3] + "/sizes.c", "w").write("\n".join(c) + "\n")
    open(sys.argv[3] + "/sizes.rhom", "w").write("import wgpu\n" + "\n".join(r) + "\n")

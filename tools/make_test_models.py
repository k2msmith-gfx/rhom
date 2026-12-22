"""Write the small glTF models that the tests load, into tests/models/.

    python3 tools/make_test_models.py

box.gltf and box.glb hold the same scene: a cube of side 1 with normals,
texture coordinates and a 4 by 4 checker texture (PNG), used by three
nodes. The root node moves its child 2 along x; the child is scaled by 2;
the third node mirrors the cube in x, which turns its triangles over.
"""

import base64
import json
import os
import struct
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "..", "tests", "models")


def png(width, height, rgba):
    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body) & 0xFFFFFFFF)
    rows = b"".join(b"\x00" + bytes(rgba[y * width * 4:(y + 1) * width * 4]) for y in range(height))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


def cube():
    # Each face: its normal, and two axes along it; four corners each.
    faces = [((1, 0, 0), (0, 0, -1), (0, 1, 0)), ((-1, 0, 0), (0, 0, 1), (0, 1, 0)),
             ((0, 1, 0), (1, 0, 0), (0, 0, -1)), ((0, -1, 0), (1, 0, 0), (0, 0, 1)),
             ((0, 0, 1), (1, 0, 0), (0, 1, 0)), ((0, 0, -1), (-1, 0, 0), (0, 1, 0))]
    positions, normals, uvs, indices = [], [], [], []
    for n, u, v in faces:
        base = len(positions)
        for su, sv in [(-1, -1), (1, -1), (1, 1), (-1, 1)]:
            positions.append(tuple(0.5 * (n[i] + su * u[i] + sv * v[i]) for i in range(3)))
            normals.append(n)
            uvs.append(((su + 1) / 2, (1 - sv) / 2))
        indices += [base, base + 1, base + 2, base, base + 2, base + 3]
    return positions, normals, uvs, indices


def build():
    positions, normals, uvs, indices = cube()
    blob = b"".join(struct.pack("<3f", *p) for p in positions)
    blob += b"".join(struct.pack("<3f", *n) for n in normals)
    blob += b"".join(struct.pack("<2f", *t) for t in uvs)
    blob += b"".join(struct.pack("<H", i) for i in indices)
    while len(blob) % 4:
        blob += b"\x00"
    n = len(positions)
    checker = []
    for y in range(4):
        for x in range(4):
            checker += [255, 255, 255, 255] if (x + y) % 2 == 0 else [255, 0, 0, 255]
    texture = png(4, 4, checker)
    gltf = {
        "asset": {"version": "2.0", "generator": "rhom tools/make_test_models.py"},
        "scene": 0,
        "scenes": [{"nodes": [0, 2]}],
        "nodes": [
            {"name": "moved", "translation": [2, 0, 0], "children": [1]},
            {"name": "scaled", "mesh": 0, "scale": [2, 2, 2]},
            {"name": "mirrored", "mesh": 0, "scale": [-1, 1, 1]},
        ],
        "meshes": [{"name": "box", "primitives": [{
            "attributes": {"POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2},
            "indices": 3, "material": 0}]}],
        "materials": [{"name": "checker", "pbrMetallicRoughness": {
            "baseColorFactor": [1, 0.5, 0.25, 1], "metallicFactor": 0.25, "roughnessFactor": 0.75,
            "baseColorTexture": {"index": 0}}, "emissiveFactor": [0, 0, 0.5]}],
        "textures": [{"source": 0}],
        "images": [{"mimeType": "image/png", "bufferView": 4}],
        "buffers": [{"byteLength": 0}],
        "bufferViews": [
            {"buffer": 0, "byteOffset": 0, "byteLength": n * 12},
            {"buffer": 0, "byteOffset": n * 12, "byteLength": n * 12},
            {"buffer": 0, "byteOffset": n * 24, "byteLength": n * 8},
            {"buffer": 0, "byteOffset": n * 32, "byteLength": len(indices) * 2},
        ],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": n, "type": "VEC3",
             "min": [-0.5, -0.5, -0.5], "max": [0.5, 0.5, 0.5]},
            {"bufferView": 1, "componentType": 5126, "count": n, "type": "VEC3"},
            {"bufferView": 2, "componentType": 5126, "count": n, "type": "VEC2"},
            {"bufferView": 3, "componentType": 5123, "count": len(indices), "type": "SCALAR"},
        ],
    }
    # The texture follows the vertices in the one buffer.
    gltf["bufferViews"].append({"buffer": 0, "byteOffset": len(blob), "byteLength": len(texture)})
    blob += texture
    while len(blob) % 4:
        blob += b"\x00"
    gltf["buffers"][0]["byteLength"] = len(blob)
    return gltf, blob


def main():
    os.makedirs(OUT, exist_ok=True)
    gltf, blob = build()
    embedded = json.loads(json.dumps(gltf))
    embedded["buffers"][0]["uri"] = "data:application/octet-stream;base64," + base64.b64encode(blob).decode()
    with open(os.path.join(OUT, "box.gltf"), "w") as f:
        json.dump(embedded, f, indent=1)
    text = json.dumps(gltf).encode()
    while len(text) % 4:
        text += b" "
    glb = struct.pack("<III", 0x46546C67, 2, 12 + 8 + len(text) + 8 + len(blob))
    glb += struct.pack("<II", len(text), 0x4E4F534A) + text
    glb += struct.pack("<II", len(blob), 0x004E4942) + blob
    with open(os.path.join(OUT, "box.glb"), "wb") as f:
        f.write(glb)


main()

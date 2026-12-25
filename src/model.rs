//! glTF 2.0 models: `load_gltf(path)` reads a .gltf (with its .bin and
//! textures, or with them inside as data) or a .glb file.
//!
//! The model is given as a list of parts, one for each piece of a mesh
//! (a glTF "primitive") that is drawn with triangles, in the order the
//! default scene reaches them. The tree of nodes is flattened: positions
//! and normals are in the scene's own space, with every node's transform
//! applied, so a program draws the parts as they are.
//!
//! Each part is a tuple, which the package `gltf` turns into its struct
//! `Part`:
//!
//!   (name, positions, normals, uvs, indices, color, metallic, roughness, emissive,
//!    texture, glow, surface, bumps, bumpiness)
//!
//! as str, [vec3], [vec3], [vec2], [int], vec4, float, float, vec3, four
//! images or `none`, and a float. The images are the base colour's texture;
//! the emissive one that `emissive` multiplies; the surface, whose green is
//! the roughness and blue the metalness that `roughness` and `metallic`
//! multiply; and the normal map, whose colours are directions along the
//! surface's tangent, bitangent and normal, scaled sideways by `bumpiness`.
//! A texture's pixels are as the file has them, from 0 to 1, as `save` would
//! write them back; they are not converted to linear light.

use crate::gc;
use crate::graphics::{ArrayObj, Entry, ImageObj};
use crate::runtime::{fail, unusable};
use crate::types::Ty;
use crate::value::*;
use std::collections::HashMap;

type Mat = [[f32; 4]; 4];

const IDENTITY: Mat = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

/// `a * b`, for matrices kept column by column as glTF keeps them.
fn mul(a: &Mat, b: &Mat) -> Mat {
    let mut out = [[0.0; 4]; 4];
    for (c, column) in out.iter_mut().enumerate() {
        for (r, cell) in column.iter_mut().enumerate() {
            *cell = (0..4).map(|k| a[k][r] * b[c][k]).sum();
        }
    }
    out
}

fn point(m: &Mat, p: [f32; 3]) -> [f32; 3] {
    let mut out = [0.0; 3];
    for (r, x) in out.iter_mut().enumerate() {
        *x = m[0][r] * p[0] + m[1][r] * p[1] + m[2][r] * p[2] + m[3][r];
    }
    out
}

fn normalize(v: [f32; 3]) -> [f32; 3] {
    let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if n > 0.0 { [v[0] / n, v[1] / n, v[2] / n] } else { [0.0, 1.0, 0.0] }
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// The matrix that turns normals as `m` turns points (the inverse of its
/// transpose, 3 by 3), and whether `m` mirrors, which turns triangles over.
fn normal_matrix(m: &Mat) -> ([[f32; 3]; 3], bool) {
    // The columns of the 3 by 3 part.
    let (x, y, z) = ([m[0][0], m[0][1], m[0][2]], [m[1][0], m[1][1], m[1][2]], [m[2][0], m[2][1], m[2][2]]);
    let det = x[0] * (y[1] * z[2] - y[2] * z[1]) - y[0] * (x[1] * z[2] - x[2] * z[1]) + z[0] * (x[1] * y[2] - x[2] * y[1]);
    // The inverse transpose's columns are the cross products of the columns, over the determinant.
    let k = if det.abs() > 1e-20 { 1.0 / det } else { 0.0 };
    let scale = |v: [f32; 3]| [v[0] * k, v[1] * k, v[2] * k];
    ([scale(cross(y, z)), scale(cross(z, x)), scale(cross(x, y))], det < 0.0)
}

fn turn(n: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    normalize([
        n[0][0] * v[0] + n[1][0] * v[1] + n[2][0] * v[2],
        n[0][1] * v[0] + n[1][1] * v[1] + n[2][1] * v[2],
        n[0][2] * v[0] + n[1][2] * v[1] + n[2][2] * v[2],
    ])
}

/// A packed array of floats: `per` of them to an element of type `ty`.
fn float_array(ty: Ty, per: usize, xs: &[f32]) -> Value {
    let mut a = ArrayObj::new(ty);
    let n = (xs.len() / per) as u64;
    a.reserve(n);
    unsafe { std::ptr::copy_nonoverlapping(xs.as_ptr(), a.data as *mut f32, xs.len()) };
    a.len = n;
    Value::array(a)
}

fn int_array(xs: &[u32]) -> Value {
    let mut a = ArrayObj::new(Ty::Int);
    a.reserve(xs.len() as u64);
    let data = a.data as *mut i64;
    for (i, x) in xs.iter().enumerate() {
        unsafe { *data.add(i) = *x as i64 };
    }
    a.len = xs.len() as u64;
    Value::array(a)
}

/// A texture as a Rhom image, with red, green, blue and alpha from 0 to 1.
fn texture(data: &gltf::image::Data) -> Value {
    use gltf::image::Format::*;
    let (w, h) = (data.width as usize, data.height as usize);
    let (channels, bytes) = match data.format {
        R8 => (1, 1),
        R8G8 => (2, 1),
        R8G8B8 => (3, 1),
        R8G8B8A8 => (4, 1),
        R16 => (1, 2),
        R16G16 => (2, 2),
        R16G16B16 => (3, 2),
        R16G16B16A16 => (4, 2),
        R32G32B32FLOAT => (3, 4),
        R32G32B32A32FLOAT => (4, 4),
    };
    let read = |i: usize| -> f32 {
        let at = &data.pixels[i * bytes..];
        match bytes {
            1 => at[0] as f32 / 255.0,
            2 => u16::from_le_bytes([at[0], at[1]]) as f32 / 65535.0,
            _ => f32::from_le_bytes([at[0], at[1], at[2], at[3]]),
        }
    };
    let mut pixels = vec![0.0f32; w * h * 4];
    for (p, out) in pixels.chunks_exact_mut(4).enumerate() {
        let c: Vec<f32> = (0..channels).map(|k| read(p * channels + k)).collect();
        // One channel is grey; two are grey and alpha.
        let (rgb, alpha) = match channels {
            1 => ([c[0]; 3], 1.0),
            2 => ([c[0]; 3], c[1]),
            3 => ([c[0], c[1], c[2]], 1.0),
            _ => ([c[0], c[1], c[2]], c[3]),
        };
        out.copy_from_slice(&[rgb[0], rgb[1], rgb[2], alpha]);
    }
    image_of(w, h, pixels)
}

/// An image of red, green, blue and alpha for each pixel, row by row.
fn image_of(w: usize, h: usize, pixels: Vec<f32>) -> Value {
    let image = ImageObj { width: w as u64, height: h as u64, data: leak_slice(pixels) };
    gc::register(Value { tag: IMAGE, bits: leak(image) as u64 }, w * h * 16)
}

/// `load_image(path)`: a PNG, a JPEG or a Radiance .hdr file as an image.
unsafe extern "C" fn builtin_load_image(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let path = *argv;
    if path.tag != STR {
        return unusable("load_image", "the name of a .png, .jpg or .hdr file", path);
    }
    let path = path.as_str();
    let picture = match image::open(path) {
        Ok(picture) => picture,
        Err(image::ImageError::IoError(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            return fail(format!("there is no file {path}"), 0, Some("a name that does not start with `/` is looked for in the folder `rhom` was started in"))
        }
        Err(image::ImageError::Unsupported(_)) => {
            return fail(format!("{path} is not a kind of picture that `load_image` reads"), 0, Some("it reads .png, .jpg and .hdr files"))
        }
        Err(image::ImageError::IoError(e)) if crate::io::no_directory("read", path, &e).is_some() => return crate::io::no_directory("read", path, &e).unwrap(),
        Err(e) => return fail(format!("the picture {path} cannot be read: {e}"), 0, None),
    };
    let (w, h) = (picture.width() as usize, picture.height() as usize);
    image_of(w, h, picture.into_rgba32f().into_raw())
}

struct Loader<'a> {
    buffers: &'a [gltf::buffer::Data],
    images: &'a [gltf::image::Data],
    textures: HashMap<usize, Value>,
    parts: Vec<Value>,
    skipped: usize,
}

impl Loader<'_> {
    fn node(&mut self, node: gltf::Node, parent: &Mat) {
        let world = mul(parent, &node.transform().matrix());
        if let Some(mesh) = node.mesh() {
            self.mesh(&mesh, &world);
        }
        for child in node.children() {
            self.node(child, &world);
        }
    }

    /// A texture's image, made once however many parts use it.
    fn image(&mut self, t: gltf::Texture) -> Value {
        let source = t.source().index();
        match self.images.get(source) {
            Some(data) => *self.textures.entry(source).or_insert_with(|| texture(data)),
            None => Value::NONE,
        }
    }

    fn mesh(&mut self, mesh: &gltf::Mesh, world: &Mat) {
        let (normals_m, mirrored) = normal_matrix(world);
        for (k, primitive) in mesh.primitives().enumerate() {
            if primitive.mode() != gltf::mesh::Mode::Triangles {
                self.skipped += 1;
                continue;
            }
            let reader = primitive.reader(|b| self.buffers.get(b.index()).map(|d| &d.0[..]));
            let Some(positions) = reader.read_positions() else {
                self.skipped += 1;
                continue;
            };
            let positions: Vec<[f32; 3]> = positions.map(|p| point(world, p)).collect();
            let n = positions.len();
            let mut indices: Vec<u32> = match reader.read_indices() {
                Some(ix) => ix.into_u32().filter(|&i| (i as usize) < n).collect(),
                None => (0..n as u32).collect(),
            };
            indices.truncate(indices.len() / 3 * 3);
            if mirrored {
                indices.chunks_exact_mut(3).for_each(|t| t.swap(1, 2));
            }
            let normals: Vec<[f32; 3]> = match reader.read_normals() {
                Some(ns) => ns.map(|v| turn(&normals_m, v)).collect(),
                // None in the file: each vertex takes the sum of its triangles' normals.
                None => {
                    let mut sum = vec![[0.0f32; 3]; n];
                    for t in indices.chunks_exact(3) {
                        let (a, b, c) = (positions[t[0] as usize], positions[t[1] as usize], positions[t[2] as usize]);
                        let face = cross(sub(b, a), sub(c, a));
                        for &i in t {
                            for d in 0..3 {
                                sum[i as usize][d] += face[d];
                            }
                        }
                    }
                    sum.into_iter().map(normalize).collect()
                }
            };
            let material = primitive.material();
            let pbr = material.pbr_metallic_roughness();
            let base = pbr.base_color_texture();
            let set = base.as_ref().map_or(0, |info| info.tex_coord());
            let uvs: Vec<[f32; 2]> = match reader.read_tex_coords(set) {
                Some(uv) => uv.into_f32().collect(),
                None => vec![[0.0, 0.0]; n],
            };
            let texture = base.map_or(Value::NONE, |info| self.image(info.texture()));
            let glow = material.emissive_texture().map_or(Value::NONE, |info| self.image(info.texture()));
            let surface = pbr.metallic_roughness_texture().map_or(Value::NONE, |info| self.image(info.texture()));
            let bumps = material.normal_texture();
            let bumpiness = bumps.as_ref().map_or(1.0, |b| b.scale());
            let bumps = bumps.map_or(Value::NONE, |info| self.image(info.texture()));
            let name = match (mesh.name(), mesh.primitives().len()) {
                (Some(name), 1) => name.to_string(),
                (Some(name), _) => format!("{name} {k}"),
                (None, 1) => format!("mesh {}", mesh.index()),
                (None, _) => format!("mesh {} {k}", mesh.index()),
            };
            let flat = |vs: &[[f32; 3]]| vs.iter().flatten().copied().collect::<Vec<f32>>();
            self.parts.push(Value::tuple(vec![
                Value::str(name),
                float_array(Ty::Vec(3), 3, &flat(&positions)),
                float_array(Ty::Vec(3), 3, &flat(&normals)),
                float_array(Ty::Vec(2), 2, &uvs.iter().flatten().copied().collect::<Vec<f32>>()),
                int_array(&indices),
                Value::floats(VEC4, &pbr.base_color_factor()),
                Value::float(pbr.metallic_factor() as f64),
                Value::float(pbr.roughness_factor() as f64),
                Value::floats(VEC3, &material.emissive_factor()),
                texture,
                glow,
                surface,
                bumps,
                Value::float(bumpiness as f64),
            ]));
        }
    }
}

/// What went wrong with a file, in a student's terms, with a hint.
fn trouble(path: &str, e: gltf::Error) -> Value {
    use gltf::Error::*;
    let (msg, hint) = match &e {
        Io(io) if io.kind() == std::io::ErrorKind::NotFound => (
            format!("there is no file {path}, or one of the files it names is missing"),
            "a name that does not start with `/` is looked for in the folder `rhom` was started in; a .gltf file may also need its .bin file and textures beside it".to_string(),
        ),
        Io(io) => (format!("the model {path} cannot be read: {io}"), "check that the file can be opened".to_string()),
        Deserialize(_) | Validation(_) | Binary(_) | MissingBlob | BufferLength { .. } => (
            format!("{path} is not a glTF 2.0 model that can be read: {e}"),
            "`load_gltf` reads .gltf and .glb files of glTF 2.0; a tool such as Blender can export one".to_string(),
        ),
        Image(_) | UnsupportedImageEncoding | UnsupportedImageFormat(_) => {
            (format!("a texture of {path} cannot be read: {e}"), "the textures of a model may be PNG or JPEG files".to_string())
        }
        _ => (format!("the model {path} cannot be loaded: {e}"), "check the file in a glTF viewer".to_string()),
    };
    fail(msg, 0, Some(&hint))
}

unsafe extern "C" fn builtin_load_gltf(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let path = *argv;
    if path.tag != STR {
        return unusable("load_gltf", "the name of a .gltf or .glb file", path);
    }
    let path = path.as_str();
    let (document, buffers, images) = match gltf::import(path) {
        Ok(loaded) => loaded,
        Err(e) => return trouble(path, e),
    };
    let mut loader = Loader { buffers: &buffers, images: &images, textures: HashMap::new(), parts: Vec::new(), skipped: 0 };
    match document.default_scene().or_else(|| document.scenes().next()) {
        Some(scene) => scene.nodes().for_each(|node| loader.node(node, &IDENTITY)),
        // A file without a scene still has its meshes, each in place.
        None => document.meshes().for_each(|mesh| loader.mesh(&mesh, &IDENTITY)),
    }
    if loader.parts.is_empty() {
        let why = if loader.skipped > 0 { "its meshes are drawn with points or lines, not triangles" } else { "it has no meshes" };
        return fail(format!("the model {path} has nothing to draw: {why}"), 0, None);
    }
    let mut parts = ArrayObj::new(Ty::Any);
    parts.reserve(loader.parts.len() as u64);
    let data = parts.data as *mut Value;
    for (i, part) in loader.parts.iter().enumerate() {
        *data.add(i) = *part;
    }
    parts.len = loader.parts.len() as u64;
    Value::array(parts)
}

pub fn builtins() -> Vec<Entry> {
    vec![(
        "load_image",
        "fn load_image(path)",
        "A picture from a .png, .jpg or .hdr file, as an image. A PNG's or a JPEG's colours are from 0 to 1 as the file has them, as `save` writes them; an .hdr file's are amounts of light, which may be far above 1.",
        1,
        builtin_load_image,
    ), (
        "load_gltf",
        "fn load_gltf(path)",
        "The triangles of a glTF 2.0 model (.gltf or .glb), with every node's transform applied: one tuple for each part (name, positions, normals, uvs, indices, color, metallic, roughness, emissive, texture, glow). The package `gltf` gives them names.",
        1,
        builtin_load_gltf,
    )]
}

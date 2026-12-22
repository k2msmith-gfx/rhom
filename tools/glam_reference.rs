//! Prints what glam gives for the inputs that the test `math_agrees_with_glam`
//! gives to Rhom's package `math`. Its output is kept as lib/math/glam.txt.
//!
//! To make that file again: put this file in a new cargo project as
//! src/main.rs, with `glam = "0.30"` as a dependency, and run
//! `cargo run -q > lib/math/glam.txt`.

use glam::*;
fn m(name: &str, a: Mat4) { println!("{name} {}", a.to_cols_array().iter().map(|x| format!("{:.4}", x + 0.0)).collect::<Vec<_>>().join(" ")); }
fn v(name: &str, a: &[f32]) { println!("{name} {}", a.iter().map(|x| format!("{:.4}", x + 0.0)).collect::<Vec<_>>().join(" ")); }
fn main() {
    let t = Vec3::new(1.0, 2.0, 3.0);
    let s = Vec3::new(2.0, 3.0, 4.0);
    let axis = Vec3::new(1.0, 2.0, 2.0).normalize();
    let q = Quat::from_axis_angle(axis, 0.7);
    m("from_translation", Mat4::from_translation(t));
    m("from_scale", Mat4::from_scale(s));
    m("from_rotation_x", Mat4::from_rotation_x(0.5));
    m("from_rotation_y", Mat4::from_rotation_y(0.5));
    m("from_rotation_z", Mat4::from_rotation_z(0.5));
    m("from_axis_angle", Mat4::from_axis_angle(axis, 0.7));
    m("from_quat", Mat4::from_quat(q));
    m("from_scale_rotation_translation", Mat4::from_scale_rotation_translation(s, q, t));
    m("from_rotation_translation", Mat4::from_rotation_translation(q, t));
    m("trs_product", Mat4::from_translation(t) * Mat4::from_quat(q) * Mat4::from_scale(s));
    m("look_at_rh", Mat4::look_at_rh(Vec3::new(3.0, 4.0, 5.0), Vec3::new(0.0, 1.0, 0.0), Vec3::Y));
    m("look_to_rh", Mat4::look_to_rh(Vec3::new(3.0, 4.0, 5.0), Vec3::new(-1.0, -1.0, -2.0).normalize(), Vec3::Y));
    m("look_at_lh", Mat4::look_at_lh(Vec3::new(3.0, 4.0, 5.0), Vec3::new(0.0, 1.0, 0.0), Vec3::Y));
    m("perspective_rh", Mat4::perspective_rh(1.0, 1.5, 0.1, 100.0));
    m("perspective_rh_gl", Mat4::perspective_rh_gl(1.0, 1.5, 0.1, 100.0));
    m("perspective_lh", Mat4::perspective_lh(1.0, 1.5, 0.1, 100.0));
    m("perspective_infinite_rh", Mat4::perspective_infinite_rh(1.0, 1.5, 0.1));
    m("perspective_infinite_reverse_rh", Mat4::perspective_infinite_reverse_rh(1.0, 1.5, 0.1));
    m("orthographic_rh", Mat4::orthographic_rh(-2.0, 3.0, -1.0, 4.0, 0.1, 50.0));
    m("orthographic_rh_gl", Mat4::orthographic_rh_gl(-2.0, 3.0, -1.0, 4.0, 0.1, 50.0));
    let a = Mat4::from_scale_rotation_translation(s, q, t);
    m("inverse", a.inverse());
    m("transpose", a.transpose());
    v("determinant", &[a.determinant()]);
    v("transform_point3", &a.transform_point3(Vec3::new(1.0, -2.0, 0.5)).to_array());
    v("transform_vector3", &a.transform_vector3(Vec3::new(1.0, -2.0, 0.5)).to_array());
    let p = Mat4::perspective_rh(1.0, 1.5, 0.1, 100.0);
    v("project_point3", &p.project_point3(Vec3::new(1.0, -2.0, -5.0)).to_array());
    v("mul_vec4", &(a * Vec4::new(1.0, -2.0, 0.5, 1.0)).to_array());
    v("col1", &a.col(1).to_array());
    v("row1", &a.row(1).to_array());
    v("quat_axis_angle", &q.to_array());
    v("quat_rotation_x", &Quat::from_rotation_x(0.5).to_array());
    v("quat_rotation_y", &Quat::from_rotation_y(0.5).to_array());
    v("quat_rotation_z", &Quat::from_rotation_z(0.5).to_array());
    let r = Quat::from_rotation_y(1.1);
    v("quat_mul", &(q * r).to_array());
    v("quat_mul_vec3", &(q * Vec3::new(1.0, -2.0, 0.5)).to_array());
    v("quat_inverse", &q.inverse().to_array());
    v("quat_conjugate", &q.conjugate().to_array());
    v("quat_slerp", &q.slerp(r, 0.3).to_array());
    v("quat_lerp", &q.lerp(r, 0.3).to_array());
    v("quat_from_mat4", &Quat::from_mat4(&Mat4::from_quat(q)).to_array());
    v("quat_from_euler_yxz", &Quat::from_euler(EulerRot::YXZ, 0.3, 0.4, 0.5).to_array());
    let (ax, an) = q.to_axis_angle();
    v("quat_to_axis_angle", &[ax.x, ax.y, ax.z, an]);
    v("quat_from_rotation_arc", &Quat::from_rotation_arc(Vec3::X, axis).to_array());
    let (ds, dr, dt) = a.to_scale_rotation_translation();
    v("decompose", &[ds.x, ds.y, ds.z, dr.x, dr.y, dr.z, dr.w, dt.x, dt.y, dt.z]);
}

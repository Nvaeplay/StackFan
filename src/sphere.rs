//! A sphere of icons that turns under the mouse: point placement, rotation,
//! and perspective projection. Pure math, no Win32 calls.

pub type Vec3 = [f32; 3];
pub type Mat3 = [[f32; 3]; 3];

pub const IDENTITY: Mat3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

/// Camera distance in sphere radii; smaller means stronger perspective.
const CAMERA: f32 = 4.0;

/// `n` points spread evenly over the unit sphere (a Fibonacci lattice), the
/// first one at the front so the first icon starts facing the viewer.
pub fn points(n: usize) -> Vec<Vec3> {
    let golden = std::f32::consts::PI * (3.0 - 5f32.sqrt());
    let raw: Vec<Vec3> = (0..n)
        .map(|i| {
            let y = 1.0 - 2.0 * (i as f32 + 0.5) / n as f32;
            let r = (1.0 - y * y).max(0.0).sqrt();
            let a = golden * i as f32;
            [r * a.cos(), y, r * a.sin()]
        })
        .collect();
    // Tip the lattice so its first point (at the top) faces the viewer: rotate
    // about x so that +y maps toward +z.
    let tip = rotation([1.0, 0.0, 0.0], std::f32::consts::FRAC_PI_2 * 0.6);
    raw.into_iter().map(|p| apply(&tip, p)).collect()
}

/// Rotation by `angle` radians about unit `axis` (Rodrigues' formula).
pub fn rotation(axis: Vec3, angle: f32) -> Mat3 {
    let [x, y, z] = axis;
    let (s, c) = angle.sin_cos();
    let t = 1.0 - c;
    [
        [t * x * x + c, t * x * y - s * z, t * x * z + s * y],
        [t * x * y + s * z, t * y * y + c, t * y * z - s * x],
        [t * x * z - s * y, t * y * z + s * x, t * z * z + c],
    ]
}

pub fn apply(m: &Mat3, p: Vec3) -> Vec3 {
    [
        m[0][0] * p[0] + m[0][1] * p[1] + m[0][2] * p[2],
        m[1][0] * p[0] + m[1][1] * p[1] + m[1][2] * p[2],
        m[2][0] * p[0] + m[2][1] * p[1] + m[2][2] * p[2],
    ]
}

pub fn mul(a: &Mat3, b: &Mat3) -> Mat3 {
    let mut out = [[0.0; 3]; 3];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

/// Turns the sphere as if dragged by (dx, dy) screen pixels on a sphere of
/// `radius` pixels: dragging right spins it about the vertical axis, dragging
/// down tips the top toward the viewer.
pub fn drag(m: &Mat3, dx: f32, dy: f32, radius: f32) -> Mat3 {
    let (len, r) = (dx.hypot(dy), radius.max(1.0));
    if len < 1e-3 {
        return *m;
    }
    // Screen y points down, sphere y points up.
    let axis = [dy / len, dx / len, 0.0];
    orthonormalize(&mul(&rotation(axis, len / r), m))
}

/// Re-squares a rotation matrix so rounding errors from many small turns
/// don't skew it.
fn orthonormalize(m: &Mat3) -> Mat3 {
    let norm = |v: Vec3| {
        let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-6);
        [v[0] / l, v[1] / l, v[2] / l]
    };
    let dot = |a: Vec3, b: Vec3| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let x = norm(m[0]);
    let y0 = m[1];
    let d = dot(x, y0);
    let y = norm([y0[0] - d * x[0], y0[1] - d * x[1], y0[2] - d * x[2]]);
    let z = [x[1] * y[2] - x[2] * y[1], x[2] * y[0] - x[0] * y[2], x[0] * y[1] - x[1] * y[0]];
    [x, y, z]
}

/// The rotation that turns point `p` (already rotated) a fraction `k` of the
/// way toward the front (+z), for bringing a search match into view.
pub fn toward_front(p: Vec3, k: f32) -> Mat3 {
    let axis = [p[1], -p[0], 0.0]; // p x (0, 0, 1)
    let len = axis[0].hypot(axis[1]);
    if len < 1e-4 {
        return IDENTITY;
    }
    let angle = p[2].clamp(-1.0, 1.0).acos() * k;
    rotation([axis[0] / len, axis[1] / len, 0.0], angle)
}

/// Where a rotated point lands on screen: its offset from the sphere's center
/// in pixels (y down), and its scale from perspective (about 1.33 at the front,
/// 0.8 at the back).
pub fn project(p: Vec3, radius: f32) -> (f32, f32, f32) {
    let f = CAMERA / (CAMERA - p[2]);
    (p[0] * radius * f, -p[1] * radius * f, f)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn points_are_on_the_unit_sphere_and_first_faces_front() {
        let pts = points(40);
        for p in &pts {
            assert!(close(p[0] * p[0] + p[1] * p[1] + p[2] * p[2], 1.0));
        }
        assert!(pts[0][2] > 0.5, "first point should face the viewer: {:?}", pts[0]);
    }

    #[test]
    fn dragging_right_moves_the_front_point_right() {
        let m = drag(&IDENTITY, 50.0, 0.0, 300.0);
        let p = apply(&m, [0.0, 0.0, 1.0]);
        assert!(p[0] > 0.1, "{p:?}");
    }

    #[test]
    fn dragging_down_moves_the_front_point_down() {
        let m = drag(&IDENTITY, 0.0, 50.0, 300.0);
        let (_, y, _) = project(apply(&m, [0.0, 0.0, 1.0]), 300.0);
        assert!(y > 10.0, "{y}");
    }

    #[test]
    fn toward_front_brings_a_side_point_forward() {
        let p = [1.0, 0.0, 0.0];
        let q = apply(&toward_front(p, 1.0), p);
        assert!(close(q[2], 1.0), "{q:?}");
    }

    #[test]
    fn front_is_bigger_than_back() {
        assert!(project([0.0, 0.0, 1.0], 100.0).2 > project([0.0, 0.0, -1.0], 100.0).2);
    }
}

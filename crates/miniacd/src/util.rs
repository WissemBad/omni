use glamx::DVec3;

/// Grid cell of a point: points in the same cell are merged.
// TODO: tol acts like a diameter, allowing for 0.5 * tol on either side.
pub fn point_cell(v: DVec3, tol: f64) -> [i64; 3] {
    [v.x, v.y, v.z].map(|x| (x / tol).round() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_point_cell() {
        let tol = 0.1;
        let same =
            |a: [f64; 3], b: [f64; 3]| point_cell(DVec3::from_array(a), tol) == point_cell(DVec3::from_array(b), tol);
        assert!(same([1.0, 2.0, 3.5], [1.0, 2.0, 3.54]));
        assert!(same([-1.0, 2.0, -1.04], [-1.0, 2.0, -1.0]));
        assert!(!same([1.0, 2.0, 3.0], [-1.0, -2.0, -3.0]));
        assert!(!same([1.0, 2.0, 3.5], [1.0, 2.0, 3.56]));
        assert!(!same([0.0, 0.0, 3.5], [0.0, 0.0, -3.5]));
    }
}

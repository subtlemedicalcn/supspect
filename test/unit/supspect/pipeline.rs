use super::*;

#[test]
fn percentile_matches_numpy() {
    // np.percentile([1,2,3,4,10], 99.5) == 9.88
    assert!((percentile(&[4., 1., 10., 3., 2.], 99.5) - 9.88).abs() < 1e-9);
    assert_eq!(percentile(&[5.], 99.5), 5.0);
}

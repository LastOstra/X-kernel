// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use unittest::{assert_eq, def_test};

use super::*;

#[def_test]
fn first_calibration_region_matches_old_single_region_selection() {
    let selected = first_calibration_region(|visitor| {
        visitor(FwCalibrationRegion {
            base: 0x1234_5000,
            size: 0x1000,
        });
        visitor(FwCalibrationRegion {
            base: 0x1234_6000,
            size: 0x2000,
        });
        Ok(Some(()))
    })
    .expect("capability query");
    assert_eq!(selected, Some((0x1234_5000, 0x1000)));
}

#[def_test]
fn missing_capability_and_empty_region_are_not_found() {
    assert_eq!(
        first_calibration_region(|_| Ok(None)),
        Err(KError::NotFound)
    );
    assert_eq!(first_calibration_region(|_| Ok(Some(()))), Ok(None));
}

#[def_test]
fn backend_error_is_an_invalid_input_not_absence() {
    assert_eq!(
        first_calibration_region(|_| Err(FwError::InvalidNode)),
        Err(KError::InvalidInput)
    );
}

#[def_test]
fn first_region_is_not_duplicated_or_reordered() {
    let mut seen = 0;
    let selected = first_calibration_region(|visitor| {
        visitor(FwCalibrationRegion {
            base: 0x1000,
            size: 1,
        });
        visitor(FwCalibrationRegion {
            base: 0x2000,
            size: 2,
        });
        seen += 2;
        Ok(Some(()))
    })
    .expect("capability query");
    assert_eq!(selected, Some((0x1000, 1)));
    assert_eq!(seen, 2);
}

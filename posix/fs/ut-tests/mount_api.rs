// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Input validation of `mount_setattr(2)`, checked against `fs/namespace.c`.

use kerrno::KError;
use unittest::{assert, assert_eq, assert_ne, def_test};

use super::{
    MOUNT_ATTR_SIZE_VER0, MOUNT_ATTR_VALID_FLAGS, check_mount_attr_bits, mount_attr_set_clr,
};

#[def_test]
fn every_mount_attr_bit_linux_accepts_is_accepted() {
    // `MOUNT_SETATTR_VALID_FLAGS` is FSMOUNT_VALID_FLAGS (RDONLY|NOSUID|NODEV|
    // NOEXEC|__ATIME|NODIRATIME|NOSYMFOLLOW) plus MOUNT_ATTR_IDMAP.
    const RDONLY: u64 = 0x1;
    const NOSUID: u64 = 0x2;
    const NODEV: u64 = 0x4;
    const NOEXEC: u64 = 0x8;
    const ATIME: u64 = 0x70;
    const NODIRATIME: u64 = 0x80;
    const IDMAP: u64 = 0x10_0000;
    const NOSYMFOLLOW: u64 = 0x20_0000;
    let all = RDONLY | NOSUID | NODEV | NOEXEC | ATIME | NODIRATIME | IDMAP | NOSYMFOLLOW;
    assert_eq!(MOUNT_ATTR_VALID_FLAGS, all, "the mask is Linux's");
    assert!(check_mount_attr_bits(all).is_ok());
    assert!(check_mount_attr_bits(0).is_ok());

    // 0x1000 is not a MOUNT_ATTR_* bit. An earlier revision included it, which
    // made `mount_setattr` accept a request Linux answers with EINVAL.
    assert_eq!(check_mount_attr_bits(0x1000), Err(KError::InvalidInput));
    assert_eq!(
        check_mount_attr_bits(RDONLY | 0x1000),
        Err(KError::InvalidInput)
    );
    assert_eq!(
        check_mount_attr_bits(0x4000_0000),
        Err(KError::InvalidInput)
    );
}

#[def_test]
fn the_published_mount_attr_size_is_32() {
    // `MOUNT_ATTR_SIZE_VER0` is `sizeof(struct mount_attr)` in Linux, and the
    // syscall rejects anything smaller.
    assert_eq!(MOUNT_ATTR_SIZE_VER0, 32);
}

#[def_test]
fn an_atime_request_replaces_the_whole_policy() {
    use kvfs::MountFlags;

    const ATIME: u64 = 0x70;
    const NOATIME: u64 = 0x10;
    const STRICTATIME: u64 = 0x20;
    const NODIRATIME: u64 = 0x80;

    // A non-zero atime bit without the group in `attr_clr` never reaches this
    // function: `check_mount_attr_atime` rejects it as `build_mount_kattr`
    // does, so every case below carries the group in `attr_clr`.

    // `MOUNT_ATTR_RELATIME` is zero, so "request relatime" is exactly
    // `attr_clr = MOUNT_ATTR__ATIME, attr_set = 0` -- the form systemd uses,
    // and the one an earlier revision turned into strictatime by clearing
    // both flags and setting neither.
    let (set, clr) = mount_attr_set_clr(0, ATIME);
    assert!(clr.contains(MountFlags::NOATIME));
    assert!(clr.contains(MountFlags::RELATIME));
    assert!(set.contains(MountFlags::RELATIME));

    // NOATIME replaces the whole policy too: the atime group is an enum.
    let (set, clr) = mount_attr_set_clr(NOATIME, ATIME);
    assert!(set.contains(MountFlags::NOATIME));
    assert!(!set.contains(MountFlags::RELATIME));
    assert!(clr.contains(MountFlags::RELATIME));

    // A strictatime request clears both and sets neither.
    let (set, clr) = mount_attr_set_clr(STRICTATIME, ATIME);
    assert!(clr.contains(MountFlags::NOATIME));
    assert!(clr.contains(MountFlags::RELATIME));
    assert!(!set.contains(MountFlags::RELATIME));
    assert!(!set.contains(MountFlags::NOATIME));

    // NODIRATIME is independent of the atime group and passes straight through.
    let (set, _) = mount_attr_set_clr(NODIRATIME, 0);
    assert!(set.contains(MountFlags::NODIRATIME));
}

#[def_test]
fn an_atime_request_outside_the_cleared_group_is_rejected() {
    use super::check_mount_attr_atime;

    const ATIME: u64 = 0x70;
    const NOATIME: u64 = 0x10;
    const STRICTATIME: u64 = 0x20;

    // The ABI carries the atime value in `attr_set` only together with the
    // group in `attr_clr`; `build_mount_kattr` answers EINVAL otherwise.
    assert!(check_mount_attr_atime(NOATIME, ATIME).is_ok());
    assert!(check_mount_attr_atime(STRICTATIME, ATIME).is_ok());
    assert!(check_mount_attr_atime(0, ATIME).is_ok());
    assert!(check_mount_attr_atime(0, 0).is_ok());
    assert_eq!(
        check_mount_attr_atime(NOATIME, 0),
        Err(kerrno::KError::InvalidInput)
    );
    assert_eq!(
        check_mount_attr_atime(STRICTATIME, 0),
        Err(kerrno::KError::InvalidInput)
    );
    // A partially cleared group is not a policy either.
    assert_eq!(
        check_mount_attr_atime(0, NOATIME),
        Err(kerrno::KError::InvalidInput)
    );
}

#[def_test]
fn only_representable_atime_values_are_accepted() {
    use super::check_mount_attr_atime;

    const ATIME: u64 = 0x70;
    const NOATIME: u64 = 0x10;
    const STRICTATIME: u64 = 0x20;

    // The field is an enum: 0 (relatime), NOATIME and STRICTATIME. Linux's
    // `switch` has no case for a combination and its `default` arm is EINVAL.
    assert!(check_mount_attr_atime(0, ATIME).is_ok());
    assert!(check_mount_attr_atime(NOATIME, ATIME).is_ok());
    assert!(check_mount_attr_atime(STRICTATIME, ATIME).is_ok());
    for invalid in [NOATIME | STRICTATIME, 0x40, 0x70, NOATIME | 0x40] {
        assert_eq!(
            check_mount_attr_atime(invalid, ATIME),
            Err(kerrno::KError::InvalidInput),
            "atime value {invalid:#x} is not representable"
        );
    }
}

// The `fsconfig(2)` `FSCONFIG_SET_FLAG` half of the new mount API, checked
// against Linux's `vfs_parse_sb_flag()`.
//
// These tests exist because `mount -o remount,rw` used to report success and
// leave the superblock read-only: `FSCONFIG_CMD_RECONFIGURE` passed one word as
// both the requested flags and the mask, and `SuperBlock::reconfigure` merges
// with `(initial & !mask) | (value & mask)`. Clearing a bit therefore also
// removed it from the mask, reducing the merge to `initial | value`, which can
// only ever set flags.
fn opened_state() -> super::FsContextState {
    // The shape `sys_fsopen` starts a context with.
    super::FsContextState {
        fs_type: alloc::string::String::from("test"),
        source: None,
        options: alloc::vec::Vec::new(),
        sb_flags: kvfs::SuperBlockFlags::empty(),
        sb_flags_mask: kvfs::SuperBlockFlags::empty(),
        super_block: None,
    }
}

fn picked_state(live_flags: kvfs::SuperBlockFlags) -> super::FsContextState {
    // The shape `sys_fspick` seeds from the live superblock: Linux's
    // `fs_context_for_reconfigure(dentry, sb->s_flags, SB_RDONLY)`.
    super::FsContextState {
        fs_type: alloc::string::String::from("test"),
        source: None,
        options: alloc::vec::Vec::new(),
        sb_flags: live_flags,
        sb_flags_mask: kvfs::SuperBlockFlags::RDONLY,
        super_block: None,
    }
}

#[def_test]
fn a_read_write_request_names_rdonly_in_the_mask() {
    use kvfs::SuperBlockFlags;

    let mut state = picked_state(SuperBlockFlags::RDONLY | SuperBlockFlags::NOATIME);
    super::apply_flag_key(&mut state, "rw");

    // The requested value clears `RDONLY` ...
    assert!(!state.sb_flags.contains(SuperBlockFlags::RDONLY));
    // ... and the bit must still be in the mask, or the merge restores it from
    // the live flags and the request becomes a silent no-op.
    assert!(state.sb_flags_mask.contains(SuperBlockFlags::RDONLY));
    // The mask and the value must differ here: equal words are the defect.
    assert_ne!(state.sb_flags, state.sb_flags_mask);
    // `rw` names a superblock flag, so it never reaches the option list and
    // never reaches the filesystem parser.
    assert!(state.options.is_empty());
}

#[def_test]
fn a_read_only_request_sets_rdonly_in_both_words() {
    use kvfs::SuperBlockFlags;

    let mut state = picked_state(SuperBlockFlags::NOATIME);
    super::apply_flag_key(&mut state, "ro");
    assert!(state.sb_flags.contains(SuperBlockFlags::RDONLY));
    assert!(state.sb_flags_mask.contains(SuperBlockFlags::RDONLY));
    assert!(state.sb_flags.contains(SuperBlockFlags::NOATIME));
    assert!(state.options.is_empty());
}

#[def_test]
fn an_unrelated_flag_key_stays_a_filesystem_option() {
    use kvfs::SuperBlockFlags;

    // `generic/082` depends on this: an unknown remount option must be handed to
    // the filesystem so the remount fails and quota stays enabled, instead of
    // being dropped or folded into the superblock flag words.
    let mut state = opened_state();
    super::apply_flag_key(&mut state, "usrquota");
    super::apply_flag_key(&mut state, "nosuchopt");
    assert_eq!(
        state.options,
        alloc::vec![alloc::string::String::from("usrquota"), alloc::string::String::from("nosuchopt")]
    );
    assert_eq!(state.sb_flags, SuperBlockFlags::empty());
    assert_eq!(state.sb_flags_mask, SuperBlockFlags::empty());
}

#[def_test]
fn an_accumulated_sequence_targets_only_rdonly() {
    use kvfs::SuperBlockFlags;

    // util-linux renders `mount -o remount,ro` and `,rw` as separate SET_FLAG
    // calls on one context, so the last one wins while every other flag stays
    // out of the merge entirely.
    let mut state = picked_state(SuperBlockFlags::RDONLY | SuperBlockFlags::NOATIME);
    super::apply_flag_key(&mut state, "ro");
    super::apply_flag_key(&mut state, "rw");
    assert_eq!(state.sb_flags, SuperBlockFlags::NOATIME);
    assert_eq!(state.sb_flags_mask, SuperBlockFlags::RDONLY);
}

#[def_test]
fn fspick_accepts_exactly_the_linux_flag_word() {
    // `FSPICK_VALID_FLAGS` in fs/namespace.c.
    const CLOEXEC: u32 = 0x1;
    const SYMLINK_NOFOLLOW: u32 = 0x2;
    const NO_AUTOMOUNT: u32 = 0x4;
    const EMPTY_PATH: u32 = 0x8;
    assert_eq!(
        super::FSPICK_VALID_FLAGS,
        CLOEXEC | SYMLINK_NOFOLLOW | NO_AUTOMOUNT | EMPTY_PATH
    );
    // `FSPICK_NO_AUTOMOUNT` is accepted but needs no behaviour of its own: this
    // kernel never automounts during a pathname walk.
}

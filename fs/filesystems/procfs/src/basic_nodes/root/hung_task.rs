// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! System-wide hung-task sysctls. An inherited writable fd still requires root.

use watchdog::hung_task::Control;

use super::*;

struct HungTaskFile(Control);

impl SimpleFileOps for HungTaskFile {
    fn read_all(&self) -> VfsResult<Cow<'_, [u8]>> {
        Ok(Cow::Owned(format!("{}\n", self.0.value()).into_bytes()))
    }

    fn write(&self, _file: &VfsFile, data: &[u8], offset: u64) -> VfsResult<usize> {
        if ktask::current().try_as_thread().is_none() || !kprocess::current_cred().has_root_euid() {
            return Err(VfsError::OperationNotPermitted);
        }
        if offset != 0 || data.is_empty() {
            return Ok(data.len());
        }
        let token = data
            .split(u8::is_ascii_whitespace)
            .find(|token| !token.is_empty())
            .ok_or(VfsError::InvalidInput)?;
        if token.len() > 20 {
            return Err(VfsError::InvalidInput);
        }
        let text = core::str::from_utf8(token).map_err(|_| VfsError::InvalidInput)?;
        let (negative, digits) = text.strip_prefix('-').map_or((false, text), |s| (true, s));
        let (digits, radix) = if let Some(hex) = digits
            .strip_prefix("0x")
            .or_else(|| digits.strip_prefix("0X"))
        {
            (hex, 16)
        } else if digits.starts_with('0') {
            (digits, 8)
        } else {
            (digits, 10)
        };
        if digits.starts_with(['-', '+']) {
            return Err(VfsError::InvalidInput);
        }
        let magnitude = i64::from_str_radix(digits, radix).map_err(|_| VfsError::InvalidInput)?;
        if !self.0.set(if negative { -magnitude } else { magnitude }) {
            return Err(VfsError::InvalidInput);
        }
        Ok(data.len())
    }
}

pub(super) fn add_controls(kernel: &mut DirMapping, fs: &Arc<SimpleFs>) {
    for (name, control) in [
        ("hung_task_timeout_secs", Control::Timeout),
        ("hung_task_check_interval_secs", Control::Interval),
        ("hung_task_check_count", Control::CheckCount),
        ("hung_task_warnings", Control::Warnings),
        ("hung_task_panic", Control::Panic),
        ("hung_task_detect_count", Control::DetectCount),
        ("hung_task_all_cpu_backtrace", Control::AllCpuBacktrace),
        ("hung_task_sys_info", Control::SysInfo),
    ] {
        let file = SimpleFile::new_regular_with_permission(
            fs.clone(),
            NodePermission::from_bits_truncate(0o644),
            HungTaskFile(control),
        );
        kernel.add(name, root_sysctl_inode(file));
    }
}

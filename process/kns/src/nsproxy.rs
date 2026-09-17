// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Namespace proxy — the namespace reference bundle for a process.

use alloc::sync::Arc;

use fs_context::FsStruct;
use kcgroup::CgroupNamespace;
use kidentity::root_pid_namespace;
use klazy::Once;
use kvfs::MntNamespace;

use crate::{
    error::CloneNsError, ipc::IpcNamespace, net::NetNamespace, nsfd::NsFd, pid::PidNamespace,
    time::TimeNamespace, types::NamespaceFlags, uts::UtsNamespace,
};

static INIT_NSPROXY: Once<Arc<NsProxy>> = Once::new();

/// Filesystem-context mode used while cloning namespace references.
pub enum NamespaceFsContext<'a> {
    /// The child shares `fs_struct` with the parent, so `CLONE_NEWNS` is invalid.
    Shared,
    /// The child has a private `fs_struct` that may be retargeted on `CLONE_NEWNS`.
    Private(&'a mut FsStruct),
}

/// Bundle of namespace references held by a process.
///
/// Analogous to Linux's `struct nsproxy`. Each field is an `Arc` so that
/// namespaces can be shared between processes through `fork` without
/// `CLONE_NEW*`, or selected references can be copied during child creation.
/// This crate does not implement runtime `unshare` or `setns` replacement.
/// User namespaces belong to credentials, and the active PID namespace belongs
/// to task identity rather than this bundle.
pub struct NsProxy {
    pub(crate) mnt_ns: Arc<MntNamespace>,
    pub(crate) uts_ns: Arc<UtsNamespace>,
    pub(crate) ipc_ns: Arc<IpcNamespace>,
    pub(crate) pid_ns_for_children: Arc<PidNamespace>,
    pub(crate) net_ns: Arc<NetNamespace>,
    pub(crate) cgroup_ns: Arc<CgroupNamespace>,
    pub(crate) time_ns: Arc<TimeNamespace>,
    pub(crate) time_ns_for_children: Arc<TimeNamespace>,
}

/// Errors reported by [`NsProxy::prepare_unshare`] and [`NsProxy::with_namespace`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnshareError {
    /// A namespace creation flag was requested without the required
    /// capability (`CAP_SYS_ADMIN` in the absence of user namespaces).
    NotPermitted,
    /// A Linux unshare rule rejected the flag combination (e.g. `NEWNS` while
    /// the `fs_struct` is shared with another task and `CLONE_FS` was not
    /// given) or the flag set is otherwise invalid.
    InvalidArgument,
    /// The requested namespace kind is not implemented yet and must not fall
    /// back to pseudo-isolation (`NEWNET`, `NEWUSER`, `NEWCGROUP`, `NEWTIME`).
    Unsupported,
    /// Mount-namespace copy or filesystem-context retargeting failed.
    Mount(kvfs::VfsError),
}

/// Permission and sharing facts the process layer supplies to [`unshare`].
///
/// `kns` deliberately stays free of a process-runtime dependency, so the caller
/// resolves privilege and fs-sharing state before calling
/// [`NsProxy::prepare_unshare`].
///
/// [`unshare`]: NsProxy::prepare_unshare
#[derive(Clone, Copy, Debug)]
pub struct UnshareContext {
    /// Whether the caller holds `CAP_SYS_ADMIN`. X-Kernel currently uses
    /// effective-uid-zero as the capability proxy (see `kcred::Cred::is_privileged`).
    pub privileged: bool,
    /// Whether the current `fs_struct` is shared with another task (a thread of
    /// the same process or another process forked with `CLONE_FS`).
    pub fs_shared_with_others: bool,
    /// Whether the caller also requested `CLONE_FS`.
    pub unshare_fs: bool,
    /// Whether the caller also requested `CLONE_FILES`.
    pub unshare_files: bool,
}

/// Validated, ready-to-commit unshare result produced by
/// [`NsProxy::prepare_unshare`].
///
/// Construction performs every Linux acl/combination check; the process layer
/// commits the bundle by replacing its stored namespace proxy (and filesystem
/// context when [`Self::new_fs`] is present) and, when requested, unsharing the
/// file-descriptor table.
pub struct PreparedUnshare {
    /// Namespace bundle with the requested references copied.
    pub(crate) nsproxy: Arc<NsProxy>,
    /// Private filesystem context to install when `NEWNS` or `CLONE_FS` was
    /// requested. `None` when the process keeps its current context.
    pub(crate) new_fs: Option<FsStruct>,
    /// Whether the file-descriptor table must be unshared on commit.
    pub(crate) unshare_files: bool,
}

impl PreparedUnshare {
    /// Returns the namespace bundle to commit.
    pub fn nsproxy(&self) -> &Arc<NsProxy> {
        &self.nsproxy
    }

    /// Returns the private filesystem context to install, if one was prepared.
    pub fn new_fs(&self) -> Option<&FsStruct> {
        self.new_fs.as_ref()
    }

    /// Returns whether the commit must also unshare the file-descriptor table.
    pub fn unshare_files(&self) -> bool {
        self.unshare_files
    }
}

impl NsProxy {
    /// Returns the mount namespace.
    pub fn mnt_ns(&self) -> &Arc<MntNamespace> {
        &self.mnt_ns
    }

    /// Returns the UTS namespace.
    pub fn uts_ns(&self) -> &Arc<UtsNamespace> {
        &self.uts_ns
    }

    /// Returns the IPC namespace.
    pub fn ipc_ns(&self) -> &Arc<IpcNamespace> {
        &self.ipc_ns
    }

    /// Returns the PID namespace used for future children.
    pub fn pid_ns_for_children(&self) -> &Arc<PidNamespace> {
        &self.pid_ns_for_children
    }

    /// Returns the network namespace.
    pub fn net_ns(&self) -> &Arc<NetNamespace> {
        &self.net_ns
    }

    /// Returns the cgroup namespace.
    pub fn cgroup_ns(&self) -> &Arc<CgroupNamespace> {
        &self.cgroup_ns
    }

    /// Returns the time namespace.
    pub fn time_ns(&self) -> &Arc<TimeNamespace> {
        &self.time_ns
    }

    /// Returns the time namespace used for future children.
    pub fn time_ns_for_children(&self) -> &Arc<TimeNamespace> {
        &self.time_ns_for_children
    }

    /// Creates the initial `NsProxy` used by the init process.
    ///
    /// # Panics
    ///
    /// Panics if the initial VFS mount namespace has not been installed.
    /// Boot must initialize VFS before calling this entry point.
    pub fn new_initial() -> Arc<Self> {
        Arc::clone(INIT_NSPROXY.call_once(|| {
            let mnt_ns =
                MntNamespace::initial().expect("initial VFS mount namespace must be initialized");
            Self::new_initial_with_mnt_ns(mnt_ns)
        }))
    }

    /// Creates an initial `NsProxy` with an explicit mount namespace.
    pub fn new_initial_with_mnt_ns(mnt_ns: Arc<MntNamespace>) -> Arc<Self> {
        let root_pid_ns = root_pid_namespace().clone();
        let time_ns = Arc::new(TimeNamespace::new());
        Arc::new(Self {
            mnt_ns,
            uts_ns: Arc::new(UtsNamespace::new()),
            ipc_ns: Arc::new(IpcNamespace::new()),
            pid_ns_for_children: root_pid_ns,
            net_ns: Arc::new(NetNamespace::new()),
            cgroup_ns: CgroupNamespace::initial(),
            time_ns: time_ns.clone(),
            time_ns_for_children: time_ns,
        })
    }

    /// Creates a child `NsProxy` based on clone flags.
    ///
    /// - Without any `CLONE_NEW*` flags, namespace references are shared.
    /// - With `CLONE_NEWNS`, a new mount namespace is cloned from the parent.
    /// - With `CLONE_NEWUTS`, a new `UtsNamespace` is cloned from the parent.
    /// - With `CLONE_NEWIPC`, a new empty `IpcNamespace` is created.
    /// - With `CLONE_NEWPID`, a child PID namespace is created below the parent
    ///   and installed as `pid_ns_for_children`; the child task identity is
    ///   allocated in it by the process layer.
    /// - Unimplemented flags (`CLONE_NEWCGROUP`, `CLONE_NEWNET`, etc.) return an
    ///   error so the caller can translate it to the appropriate errno.
    ///
    /// # Errors
    ///
    /// Returns `CloneNsError::Unimplemented` for NEWNET, NEWUSER, NEWCGROUP,
    /// NEWPID, or NEWTIME. Returns `CloneNsError::InvalidFlagCombination` for
    /// NEWNS with a shared filesystem context. Mount cloning or root/pwd retarget
    /// errors are wrapped in `CloneNsError::Mount`.
    ///
    /// # Panics
    ///
    /// With NEWNS, panics if the private context has no initialized root or pwd.
    /// The caller must prepare a mounted private context before cloning.
    ///
    /// # Example
    ///
    /// After VFS boot initialization, clone the mount namespace using a private,
    /// already-mounted filesystem context:
    ///
    /// ```no_run
    /// extern crate alloc;
    /// use fs_context::FsStruct;
    /// use kns::{NamespaceFlags, NamespaceFsContext, NsProxy};
    /// let parent = NsProxy::new_initial();
    /// let mut fs = FsStruct::new(parent.mnt_ns().visible_root_path());
    /// let child = parent
    ///     .clone_for_child(NamespaceFlags::NEWNS, NamespaceFsContext::Private(&mut fs))
    ///     .unwrap();
    /// assert!(!alloc::sync::Arc::ptr_eq(parent.mnt_ns(), child.mnt_ns()));
    /// ```
    pub fn clone_for_child(
        &self,
        flags: NamespaceFlags,
        fs_context: NamespaceFsContext<'_>,
    ) -> Result<Arc<Self>, CloneNsError> {
        // Reject unimplemented namespace flags
        let unimplemented = NamespaceFlags::NEWNET
            | NamespaceFlags::NEWUSER
            | NamespaceFlags::NEWCGROUP
            | NamespaceFlags::NEWTIME;
        if flags.intersects(unimplemented) {
            return Err(CloneNsError::Unimplemented);
        }

        let mnt_ns = match (flags.contains(NamespaceFlags::NEWNS), fs_context) {
            (false, _) => self.mnt_ns.clone(),
            (true, NamespaceFsContext::Shared) => {
                return Err(CloneNsError::InvalidFlagCombination);
            }
            (true, NamespaceFsContext::Private(fs)) => {
                let (root, pwd) = fs.root_and_pwd();
                let cloned = self
                    .mnt_ns
                    .clone_with_root_and_pwd(&root, &pwd)
                    .map_err(CloneNsError::Mount)?;
                fs.replace_root_and_pwd(cloned.root, cloned.pwd)
                    .map_err(CloneNsError::Mount)?;
                cloned.namespace
            }
        };

        let uts_ns = if flags.contains(NamespaceFlags::NEWUTS) {
            Arc::new(UtsNamespace::clone_from(&self.uts_ns))
        } else {
            self.uts_ns.clone()
        };

        let ipc_ns = if flags.contains(NamespaceFlags::NEWIPC) {
            Arc::new(IpcNamespace::new())
        } else {
            self.ipc_ns.clone()
        };

        let pid_ns_for_children = if flags.contains(NamespaceFlags::NEWPID) {
            PidNamespace::new_child(&self.pid_ns_for_children)
        } else {
            self.pid_ns_for_children.clone()
        };

        Ok(Arc::new(Self {
            mnt_ns,
            uts_ns,
            ipc_ns,
            pid_ns_for_children,
            net_ns: self.net_ns.clone(),
            cgroup_ns: self.cgroup_ns.clone(),
            time_ns: self.time_ns.clone(),
            time_ns_for_children: self.time_ns_for_children.clone(),
        }))
    }

    /// Two-phase `unshare(2)` preparation: validates and builds the replacement
    /// namespace bundle without touching the running process.
    ///
    /// Every Linux rule that can fail is checked here so the commit phase only
    /// installs precomputed state:
    ///
    /// - `NEWNET`, `NEWUSER`, `NEWCGROUP`, and `NEWTIME` are rejected with
    ///   [`UnshareError::Unsupported`]. The X-Kernel container plan forbids
    ///   creating namespace objects that only change an ID without isolating
    ///   the underlying tables.
    /// - Any `NEW*` flag requires [`UnshareContext::privileged`]
    ///   (`CAP_SYS_ADMIN` in the absence of user namespaces).
    /// - `NEWNS` while the `fs_struct` is shared with another task and
    ///   `CLONE_FS` was not also requested is `EINVAL`, matching Linux
    ///   `check_fs_flag()`.
    /// - `NEWNS` clones the mount tree at the current root/pwd and builds a
    ///   private `FsStruct` retargeted into the clone.
    ///
    /// `CLONE_FS` without `NEWNS` still detaches a private `FsStruct` copy;
    /// `CLONE_FILES` is recorded in [`PreparedUnshare::unshare_files`] and
    /// applied by the commit phase.
    ///
    /// # Errors
    ///
    /// See [`UnshareError`] for the error contract; mount-tree copy and path
    /// retarget failures are wrapped in [`UnshareError::Mount`].
    pub fn prepare_unshare(
        &self,
        flags: NamespaceFlags,
        context: UnshareContext,
        fs_context: &FsStruct,
    ) -> Result<PreparedUnshare, UnshareError> {
        let unsupported = NamespaceFlags::NEWNET
            | NamespaceFlags::NEWUSER
            | NamespaceFlags::NEWCGROUP
            | NamespaceFlags::NEWTIME;
        if flags.intersects(unsupported) {
            return Err(UnshareError::Unsupported);
        }

        if !flags.is_empty() && !context.privileged {
            return Err(UnshareError::NotPermitted);
        }

        if flags.contains(NamespaceFlags::NEWNS)
            && context.fs_shared_with_others
            && !context.unshare_fs
        {
            return Err(UnshareError::InvalidArgument);
        }

        let (mnt_ns, new_fs) = if flags.contains(NamespaceFlags::NEWNS) {
            let (root, pwd) = fs_context.root_and_pwd();
            let cloned = self
                .mnt_ns
                .clone_with_root_and_pwd(&root, &pwd)
                .map_err(UnshareError::Mount)?;
            let mut fs = fs_context.clone_for_process();
            fs.replace_root_and_pwd(cloned.root, cloned.pwd)
                .map_err(UnshareError::Mount)?;
            (cloned.namespace, Some(fs))
        } else {
            (self.mnt_ns.clone(), None)
        };

        let uts_ns = if flags.contains(NamespaceFlags::NEWUTS) {
            Arc::new(UtsNamespace::clone_from(&self.uts_ns))
        } else {
            self.uts_ns.clone()
        };

        let ipc_ns = if flags.contains(NamespaceFlags::NEWIPC) {
            Arc::new(IpcNamespace::new())
        } else {
            self.ipc_ns.clone()
        };

        let pid_ns_for_children = if flags.contains(NamespaceFlags::NEWPID) {
            PidNamespace::new_child(&self.pid_ns_for_children)
        } else {
            self.pid_ns_for_children.clone()
        };

        let nsproxy = Arc::new(Self {
            mnt_ns,
            uts_ns,
            ipc_ns,
            pid_ns_for_children,
            net_ns: self.net_ns.clone(),
            cgroup_ns: self.cgroup_ns.clone(),
            time_ns: self.time_ns.clone(),
            time_ns_for_children: self.time_ns_for_children.clone(),
        });

        let new_fs = new_fs.or_else(|| context.unshare_fs.then(|| fs_context.clone_for_process()));

        Ok(PreparedUnshare {
            nsproxy,
            new_fs,
            unshare_files: context.unshare_files,
        })
    }

    /// Builds a proxy with the namespace pinned by `replacement` swapped into
    /// the matching slot, used by `setns(2)`.
    ///
    /// Only the namespace field whose type matches [`NsFd::ns_type`] is
    /// replaced; every other reference is shared with the current proxy.
    ///
    /// # Errors
    ///
    /// Returns [`UnshareError::Unsupported`] for `Net`, `User`, and `Cgroup`
    /// namespaces, whose underlying tables are not isolated yet; switching only
    /// the namespace reference would create pseudo-isolation.
    pub fn with_namespace(&self, replacement: &NsFd) -> Result<Arc<Self>, UnshareError> {
        if matches!(replacement, NsFd::Net(_) | NsFd::User(_) | NsFd::Cgroup(_)) {
            return Err(UnshareError::Unsupported);
        }

        let mnt_ns = match replacement {
            NsFd::Mnt(ns) => ns.clone(),
            _ => self.mnt_ns.clone(),
        };
        let uts_ns = match replacement {
            NsFd::Uts(ns) => ns.clone(),
            _ => self.uts_ns.clone(),
        };
        let ipc_ns = match replacement {
            NsFd::Ipc(ns) => ns.clone(),
            _ => self.ipc_ns.clone(),
        };
        let pid_ns_for_children = match replacement {
            NsFd::Pid(ns) => ns.clone(),
            _ => self.pid_ns_for_children.clone(),
        };

        Ok(Arc::new(Self {
            mnt_ns,
            uts_ns,
            ipc_ns,
            pid_ns_for_children,
            net_ns: self.net_ns.clone(),
            cgroup_ns: self.cgroup_ns.clone(),
            time_ns: self.time_ns.clone(),
            time_ns_for_children: self.time_ns_for_children.clone(),
        }))
    }
}

#[cfg(unittest)]
mod tests_nsproxy {
    use alloc::sync::Arc;

    use fs_context::FsStruct;
    use kcred::initial_user_namespace;
    use kvfs::{DirMapping, MntNamespace, SimpleDir, SimpleFs};
    use unittest::def_test;

    use super::*;

    static TEST_FILE_SYSTEM_TYPE: kvfs::FileSystemType = kvfs::FileSystemType::internal("kns-test");

    fn make_mnt_namespace() -> Arc<MntNamespace> {
        let root_fs = SimpleFs::new_with(&TEST_FILE_SYSTEM_TYPE, 0, |fs| {
            let mut root = DirMapping::new();
            root.add_dir(
                "mnt",
                SimpleDir::new_maker(fs.clone(), Arc::new(DirMapping::new())),
            );
            SimpleDir::new_maker(fs, Arc::new(root))
        });
        MntNamespace::new_root(&root_fs, initial_user_namespace())
    }

    fn make_nsproxy() -> Arc<NsProxy> {
        NsProxy::new_initial_with_mnt_ns(make_mnt_namespace())
    }

    fn make_fs(nsproxy: &NsProxy) -> FsStruct {
        FsStruct::new(nsproxy.mnt_ns().visible_root_path())
    }

    fn clone_with_private_fs(parent: &NsProxy, flags: NamespaceFlags) -> Arc<NsProxy> {
        let mut fs = make_fs(parent);
        parent
            .clone_for_child(flags, NamespaceFsContext::Private(&mut fs))
            .unwrap()
    }

    #[def_test]
    fn test_nsproxy_initial_creation() {
        let first = make_nsproxy();
        let second = make_nsproxy();
        assert_eq!(first.uts_ns.nodename(), b"kylin-x");
        assert!(Arc::ptr_eq(first.cgroup_ns(), second.cgroup_ns()));
        assert!(Arc::ptr_eq(first.cgroup_ns(), &CgroupNamespace::initial()));
    }

    #[def_test]
    fn test_nsproxy_clone_without_flags_shares_namespaces() {
        let parent = make_nsproxy();
        let mut fs = make_fs(&parent);
        let child = parent
            .clone_for_child(
                NamespaceFlags::empty(),
                NamespaceFsContext::Private(&mut fs),
            )
            .unwrap();

        assert!(Arc::ptr_eq(&parent.uts_ns, &child.uts_ns));
        assert!(Arc::ptr_eq(&parent.ipc_ns, &child.ipc_ns));
        assert!(Arc::ptr_eq(&parent.mnt_ns, &child.mnt_ns));
    }

    #[def_test]
    fn test_nsproxy_clone_with_shared_fs_context_shares_mnt_namespace() {
        let parent = make_nsproxy();
        // CLONE_FS (shared fs_struct, no NEWNS): namespace references are still shared.
        let child = parent
            .clone_for_child(NamespaceFlags::empty(), NamespaceFsContext::Shared)
            .unwrap();

        assert!(Arc::ptr_eq(&parent.mnt_ns, &child.mnt_ns));
    }

    #[def_test]
    fn test_nsproxy_clone_newuts_creates_new_namespace() {
        let parent = make_nsproxy();
        parent.uts_ns.set_nodename(b"original").unwrap();

        let child = parent
            .clone_for_child(NamespaceFlags::NEWUTS, NamespaceFsContext::Shared)
            .unwrap();

        // Child gets a new UTS namespace with copied values
        assert!(!Arc::ptr_eq(&parent.uts_ns, &child.uts_ns));
        assert_eq!(child.uts_ns.nodename(), b"original");

        // Modifying child does not affect parent
        child.uts_ns.set_nodename(b"modified").unwrap();
        assert_eq!(parent.uts_ns.nodename(), b"original");
        assert_eq!(child.uts_ns.nodename(), b"modified");
    }

    #[def_test]
    fn test_nsproxy_clone_newipc_creates_new_namespace() {
        let parent = make_nsproxy();
        let child = parent
            .clone_for_child(NamespaceFlags::NEWIPC, NamespaceFsContext::Shared)
            .unwrap();

        assert!(!Arc::ptr_eq(&parent.ipc_ns, &child.ipc_ns));
    }

    #[def_test]
    fn test_nsproxy_clone_newns_creates_new_mnt_namespace() {
        let parent = make_nsproxy();
        let child = clone_with_private_fs(&parent, NamespaceFlags::NEWNS);

        assert!(!Arc::ptr_eq(&parent.mnt_ns, &child.mnt_ns));
        assert!(!Arc::ptr_eq(
            parent.mnt_ns.root_mount(),
            child.mnt_ns.root_mount()
        ));
    }

    #[def_test]
    fn test_nsproxy_clone_newns_with_clone_fs_rejected() {
        let parent = make_nsproxy();
        let result = parent.clone_for_child(NamespaceFlags::NEWNS, NamespaceFsContext::Shared);
        assert!(result.is_err());
    }

    #[def_test]
    fn test_nsproxy_clone_unimplemented_flags_rejected() {
        let parent = make_nsproxy();
        assert!(
            parent
                .clone_for_child(NamespaceFlags::NEWNET, NamespaceFsContext::Shared)
                .is_err()
        );
        assert!(
            parent
                .clone_for_child(NamespaceFlags::NEWUSER, NamespaceFsContext::Shared)
                .is_err()
        );
        assert!(
            parent
                .clone_for_child(NamespaceFlags::NEWCGROUP, NamespaceFsContext::Shared)
                .is_err()
        );
    }

    #[def_test]
    fn test_nsproxy_clone_newpid_creates_child_pid_namespace() {
        let parent = make_nsproxy();
        let child = parent
            .clone_for_child(NamespaceFlags::NEWPID, NamespaceFsContext::Shared)
            .unwrap();

        assert!(!Arc::ptr_eq(
            &parent.pid_ns_for_children,
            &child.pid_ns_for_children
        ));
        // The child namespace descends from the parent's current pid namespace.
        let parent_of_child = child
            .pid_ns_for_children
            .parent()
            .expect("child ns has parent");
        assert!(Arc::ptr_eq(parent_of_child, &parent.pid_ns_for_children));
        // Everything else is shared.
        assert!(Arc::ptr_eq(&parent.mnt_ns, &child.mnt_ns));
        assert!(Arc::ptr_eq(&parent.uts_ns, &child.uts_ns));
    }

    #[def_test]
    fn test_unshare_prepare_rejects_unsupported_and_unprivileged() {
        let proxy = make_nsproxy();
        let fs = make_fs(&proxy);
        let context = UnshareContext {
            privileged: true,
            fs_shared_with_others: false,
            unshare_fs: false,
            unshare_files: false,
        };

        for flags in [
            NamespaceFlags::NEWNET,
            NamespaceFlags::NEWUSER,
            NamespaceFlags::NEWCGROUP,
            NamespaceFlags::NEWTIME,
        ] {
            assert!(
                matches!(
                    proxy.prepare_unshare(flags, context, &fs),
                    Err(UnshareError::Unsupported)
                ),
                "{flags:?} must stay explicitly unsupported, not pseudo-isolated"
            );
        }

        // Without privilege, namespace creation is rejected with EPERM.
        assert!(matches!(
            proxy.prepare_unshare(
                NamespaceFlags::NEWUTS,
                UnshareContext {
                    privileged: false,
                    ..context
                },
                &fs
            ),
            Err(UnshareError::NotPermitted)
        ));
        // CLONE_FS / CLONE_FILES alone do not need privilege.
        assert!(
            proxy
                .prepare_unshare(
                    NamespaceFlags::empty(),
                    UnshareContext {
                        privileged: false,
                        unshare_fs: true,
                        unshare_files: true,
                        ..context
                    },
                    &fs
                )
                .is_ok()
        );
    }

    #[def_test]
    fn test_unshare_prepare_newns_rejects_shared_fs_without_clone_fs() {
        let proxy = make_nsproxy();
        let fs = make_fs(&proxy);
        assert!(matches!(
            proxy.prepare_unshare(
                NamespaceFlags::NEWNS,
                UnshareContext {
                    privileged: true,
                    fs_shared_with_others: true,
                    unshare_fs: false,
                    unshare_files: false,
                },
                &fs
            ),
            Err(UnshareError::InvalidArgument)
        ));

        // CLONE_FS lifts the shared-fs restriction.
        let prepared = proxy
            .prepare_unshare(
                NamespaceFlags::NEWNS,
                UnshareContext {
                    privileged: true,
                    fs_shared_with_others: true,
                    unshare_fs: true,
                    unshare_files: false,
                },
                &fs,
            )
            .unwrap();
        assert!(!Arc::ptr_eq(&proxy.mnt_ns, &prepared.nsproxy.mnt_ns));
        assert!(prepared.new_fs.is_some());
    }

    #[def_test]
    fn test_unshare_prepare_copies_requested_namespaces() {
        let proxy = make_nsproxy();
        let fs = make_fs(&proxy);
        let prepared = proxy
            .prepare_unshare(
                NamespaceFlags::NEWUTS | NamespaceFlags::NEWIPC | NamespaceFlags::NEWPID,
                UnshareContext {
                    privileged: true,
                    fs_shared_with_others: false,
                    unshare_fs: false,
                    unshare_files: true,
                },
                &fs,
            )
            .unwrap();

        assert!(!Arc::ptr_eq(&proxy.uts_ns, &prepared.nsproxy.uts_ns));
        assert!(!Arc::ptr_eq(&proxy.ipc_ns, &prepared.nsproxy.ipc_ns));
        assert!(!Arc::ptr_eq(
            &proxy.pid_ns_for_children,
            &prepared.nsproxy.pid_ns_for_children
        ));
        // Unselected references stay shared.
        assert!(Arc::ptr_eq(&proxy.mnt_ns, &prepared.nsproxy.mnt_ns));
        assert!(Arc::ptr_eq(&proxy.cgroup_ns, &prepared.nsproxy.cgroup_ns));
        // CLONE_FILES is recorded for the commit phase; no fs copy was drafted.
        assert!(prepared.unshare_files());
        assert!(prepared.new_fs().is_none());
    }

    #[def_test]
    fn test_unshare_prepare_clone_fs_without_newns_detaches_fs_struct() {
        let proxy = make_nsproxy();
        let fs = make_fs(&proxy);
        let prepared = proxy
            .prepare_unshare(
                NamespaceFlags::empty(),
                UnshareContext {
                    privileged: false,
                    fs_shared_with_others: false,
                    unshare_fs: true,
                    unshare_files: false,
                },
                &fs,
            )
            .unwrap();

        // The mount namespace is shared; a private fs copy is drafted.
        assert!(Arc::ptr_eq(&proxy.mnt_ns, &prepared.nsproxy.mnt_ns));
        assert!(prepared.new_fs().is_some());
    }

    #[def_test]
    fn test_with_namespace_swaps_only_requested_slot() {
        let proxy = make_nsproxy();
        let other_uts = Arc::new(UtsNamespace::new());
        other_uts.set_nodename(b"other").unwrap();

        let mut fs = make_fs(&proxy);
        let child_proxy = proxy
            .clone_for_child(NamespaceFlags::NEWPID, NamespaceFsContext::Private(&mut fs))
            .unwrap();

        // Re-enter the ORIGINAL pid namespace via an NsFd pinned to the parent.
        let swapped = child_proxy
            .with_namespace(&NsFd::Pid(proxy.pid_ns_for_children().clone()))
            .unwrap();
        assert!(Arc::ptr_eq(
            swapped.pid_ns_for_children(),
            &proxy.pid_ns_for_children
        ));
        assert!(Arc::ptr_eq(&swapped.mnt_ns, &child_proxy.mnt_ns));

        // UTS swap keeps the pid slot.
        let uts_swapped = child_proxy
            .with_namespace(&NsFd::Uts(other_uts.clone()))
            .unwrap();
        assert!(Arc::ptr_eq(&uts_swapped.uts_ns, &other_uts));
        assert!(Arc::ptr_eq(
            &uts_swapped.pid_ns_for_children,
            &child_proxy.pid_ns_for_children
        ));
    }

    #[def_test]
    fn test_with_namespace_rejects_pseudo_isolation_kinds() {
        let proxy = make_nsproxy();
        for nsfd in [
            NsFd::Net(Arc::new(crate::NetNamespace::new())),
            NsFd::User(kcred::initial_user_namespace()),
            NsFd::Cgroup(kcgroup::CgroupNamespace::initial()),
        ] {
            assert!(matches!(
                proxy.with_namespace(&nsfd),
                Err(UnshareError::Unsupported)
            ));
        }
    }

    #[def_test]
    fn test_nsproxy_clone_preserves_shared_namespaces() {
        let parent = make_nsproxy();
        let child = parent
            .clone_for_child(NamespaceFlags::NEWUTS, NamespaceFsContext::Shared)
            .unwrap();

        // Only UTS is new; everything else is shared
        assert!(Arc::ptr_eq(&parent.ipc_ns, &child.ipc_ns));
        assert!(Arc::ptr_eq(&parent.net_ns, &child.net_ns));
        assert!(Arc::ptr_eq(
            &parent.pid_ns_for_children,
            &child.pid_ns_for_children
        ));
        assert!(Arc::ptr_eq(
            &parent.time_ns_for_children,
            &child.time_ns_for_children
        ));
    }
}

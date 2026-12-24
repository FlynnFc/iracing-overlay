// Rust guideline compliant 2026-02-16

//! The overlay's side of the link to iRacing: shared memory and registry.
//!
//! Two halves, both needed before the sim can see a single degree of head
//! movement:
//!
//! - **The registry.** iRacing finds `NPClient64.dll` through a
//!   `NaturalPoint` value, `Path` under
//!   `HKCU\Software\NaturalPoint\NATURALPOINT\NPClient Location`: a folder,
//!   with a trailing backslash, to which it appends the file name. [`install`] points it at the folder `race-overlay.exe`
//!   runs from — where the DLL ships — and remembers anything it displaced
//!   (a real `TrackIR` install, opentrack) so [`restore`] can put it back when
//!   head tracking is switched off. The sim reads the value at start, so a
//!   change made while it runs needs a sim restart.
//! - **The shared memory.** [`open_host`] creates (or joins) the mapping the
//!   DLL reads, stamped as this host's. The tracker thread is its only
//!   writer — the seqlock in `head_link` has a single writer by design.
//!
//! The registry logic is written against [`PathStore`] so it is tested with
//! a fake, and the real store is tested in a scratch key; nothing here is
//! exercised against the real `NaturalPoint` key except by switching head
//! tracking on.

use std::path::PathBuf;
use std::sync::OnceLock;

use anyhow::Context;
use head_link::HeadLink;
use windows::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, INVALID_HANDLE_VALUE};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, OpenFileMappingW, PAGE_READWRITE,
};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::core::{HSTRING, PCWSTR};

/// The client DLL's file name, which iRacing appends to the registry folder.
pub const DLL_NAME: &str = "NPClient64.dll";

/// The key, under `HKEY_CURRENT_USER`, holding the client's folder.
const NPCLIENT_KEY: &str = r"Software\NaturalPoint\NATURALPOINT\NPClient Location";

/// The value in [`NPCLIENT_KEY`] holding the folder.
const NPCLIENT_VALUE: &str = "Path";

/// Longest registry string read back, in UTF-16 units: four times
/// `MAX_PATH`, as the launcher's registry reads allow.
const VALUE_BUFFER: usize = 1040;

/// The process's one view of the mapping, once open.
static VIEW: OnceLock<&'static HeadLink> = OnceLock::new();

/// `GetTickCount64()`: the clock the DLL judges the heartbeat by.
pub fn tick_ms() -> u64 {
    // SAFETY: takes no arguments and reads a system counter.
    unsafe { GetTickCount64() }
}

/// Creates or joins the shared memory and stamps it as this host's.
///
/// Mapped once per process and never unmapped, which is what makes the
/// `'static` reference sound; a second call returns the same view.
///
/// # Errors
/// Returns the system's error if the mapping cannot be created or mapped.
pub fn open_host() -> anyhow::Result<&'static HeadLink> {
    if let Some(link) = VIEW.get().copied() {
        // Joined earlier, perhaps read-only by a diagnostic: stamp it now.
        // Initialising is idempotent.
        link.initialise();
        return Ok(link);
    }
    let size = u32::try_from(head_link::SIZE).context("the link block's size")?;
    let name = head_link::MAPPING_NAME_WIDE;
    // SAFETY: a pagefile-backed section with default security; `name` is a
    // NUL-terminated wide string that outlives the call.
    let created =
        unsafe { CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, size, PCWSTR(name.as_ptr())) };
    let mapping = created.context("creating the head-tracking shared memory")?;
    let link = map(mapping).context("mapping the head-tracking shared memory")?;
    link.initialise();
    Ok(*VIEW.get_or_init(|| link))
}

/// Joins the shared memory if something already created it; `None` if not.
///
/// For the diagnostics, which must not create the object just by looking.
///
/// # Errors
/// Returns the system's error for anything but "no such object".
pub fn open_existing() -> anyhow::Result<Option<&'static HeadLink>> {
    if let Some(link) = VIEW.get().copied() {
        return Ok(Some(link));
    }
    let name = head_link::MAPPING_NAME_WIDE;
    // SAFETY: `name` is a NUL-terminated wide string that outlives the call.
    let opened = unsafe { OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, PCWSTR(name.as_ptr())) };
    let mapping = match opened {
        Ok(mapping) => mapping,
        Err(error) if error.code() == ERROR_FILE_NOT_FOUND.to_hresult() => return Ok(None),
        Err(error) => return Err(error).context("opening the head-tracking shared memory"),
    };
    let link = map(mapping).context("mapping the head-tracking shared memory")?;
    Ok(Some(*VIEW.get_or_init(|| link)))
}

/// Maps a view of `mapping`, keeping the handle open for the life of the process.
///
/// A named section loses its name the moment its last handle closes, even
/// while a view keeps the memory alive, and the DLL inside the sim can only
/// find it by name; closing the handle here made every create look absent
/// from outside (2026-10-10). The view holds the memory, the handle the name.
fn map(mapping: windows::Win32::Foundation::HANDLE) -> anyhow::Result<&'static HeadLink> {
    // SAFETY: `mapping` is a live section handle; mapping `SIZE` bytes fails
    // cleanly if the section is smaller.
    let view = unsafe { MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, head_link::SIZE) };
    let pointer = view.Value.cast::<HeadLink>();
    // Taken before `CloseHandle`, which may overwrite the thread's last error.
    let failure = pointer.is_null().then(windows::core::Error::from_thread);
    if failure.is_some() {
        // SAFETY: `mapping` is ours and, with no view on it, closed exactly once.
        let _ = unsafe { CloseHandle(mapping) };
    }
    if let Some(failure) = failure {
        return Err(failure.into());
    }
    // SAFETY: the view is page-aligned, at least `head_link::SIZE` bytes, and
    // never unmapped, so it lives for the rest of the process. `HeadLink` is
    // made only of atomics, for which every bit pattern is valid and through
    // which shared mutation — by this process and the sim's — is sound.
    Ok(unsafe { &*pointer })
}

/// Where the client folder is stored. The registry in use; a fake in tests.
pub trait PathStore {
    /// The stored folder, or `None` if there is none.
    ///
    /// # Errors
    /// Returns the system's error for anything but "not set".
    fn read(&self) -> anyhow::Result<Option<String>>;

    /// Stores `folder`.
    ///
    /// # Errors
    /// Returns the system's error, verbatim, if the write is refused.
    fn write(&self, folder: &str) -> anyhow::Result<()>;

    /// Removes the stored folder; absent already is fine.
    ///
    /// # Errors
    /// Returns the system's error if the removal is refused.
    fn remove(&self) -> anyhow::Result<()>;
}

/// The registry value the sim reads.
#[derive(Debug)]
pub struct Registry {
    /// The key under `HKEY_CURRENT_USER`.
    key: HSTRING,
}

impl Registry {
    /// The `NaturalPoint` client location the sim reads.
    pub fn natural_point() -> Self {
        Self { key: HSTRING::from(NPCLIENT_KEY) }
    }
}

impl PathStore for Registry {
    fn read(&self) -> anyhow::Result<Option<String>> {
        let mut buffer = [0_u16; VALUE_BUFFER];
        let mut size = u32::try_from(std::mem::size_of_val(&buffer)).unwrap_or(u32::MAX);
        let value = HSTRING::from(NPCLIENT_VALUE);
        // SAFETY: the data pointer and byte size describe the same live
        // buffer; `RRF_RT_REG_SZ` makes the call fail rather than write any
        // other type into it.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                &self.key,
                &value,
                RRF_RT_REG_SZ,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&raw mut size),
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        status.ok().context("reading the TrackIR client location")?;
        let length = buffer.iter().position(|unit| *unit == 0).unwrap_or(buffer.len());
        Ok(Some(String::from_utf16_lossy(buffer.get(..length).unwrap_or_default())))
    }

    fn write(&self, folder: &str) -> anyhow::Result<()> {
        let data: Vec<u16> = folder.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = u32::try_from(data.len() * 2).context("the folder is too long for the registry")?;
        let value = HSTRING::from(NPCLIENT_VALUE);
        // SAFETY: `data` is a NUL-terminated wide string of `bytes` bytes that
        // outlives the call; the key is created if it does not exist.
        let status = unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, &self.key, &value, REG_SZ.0, Some(data.as_ptr().cast()), bytes)
        };
        status.ok().context("writing the TrackIR client location")
    }

    fn remove(&self) -> anyhow::Result<()> {
        let value = HSTRING::from(NPCLIENT_VALUE);
        // SAFETY: both names are live `HSTRING`s for the duration of the call.
        let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &self.key, &value) };
        if status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        status.ok().context("removing the TrackIR client location")
    }
}

/// What [`install`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Install {
    /// The value already named this folder.
    AlreadyOurs,
    /// The value now names this folder; `displaced` is what it named before.
    Installed { displaced: Option<String> },
}

/// What [`restore`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Restore {
    /// The displaced folder is back.
    Restored,
    /// There was nothing to put back, so this folder was removed.
    Removed,
    /// The value named someone else's folder, so it was left alone.
    LeftAlone,
}

/// Points the client location at `our_folder`, keeping what it displaces.
///
/// Called when head tracking is switched on and on every start while it is
/// on: if a `TrackIR` or opentrack install has re-pointed the value since, it
/// is pointed back and the displaced folder becomes `previous`.
///
/// # Errors
/// Returns the store's error, unchanged, if it cannot be read or written.
pub fn install(store: &impl PathStore, our_folder: &str, previous: &mut Option<String>) -> anyhow::Result<Install> {
    let current = store.read()?;
    if current.as_deref().is_some_and(|folder| same_folder(folder, our_folder)) {
        return Ok(Install::AlreadyOurs);
    }
    store.write(our_folder)?;
    if current.is_some() {
        previous.clone_from(&current);
    }
    Ok(Install::Installed { displaced: current })
}

/// Undoes [`install`] when head tracking is switched off.
///
/// Puts `previous` back if the value still names `our_folder`, or removes the
/// value if there was nothing before; leaves anyone else's folder alone.
/// Either way `previous` is cleared.
///
/// # Errors
/// Returns the store's error if it cannot be read or written.
pub fn restore(store: &impl PathStore, our_folder: &str, previous: &mut Option<String>) -> anyhow::Result<Restore> {
    let current = store.read()?;
    let outcome = if current.as_deref().is_some_and(|folder| same_folder(folder, our_folder)) {
        if let Some(earlier) = previous.as_deref() {
            store.write(earlier)?;
            Restore::Restored
        } else {
            store.remove()?;
            Restore::Removed
        }
    } else {
        Restore::LeftAlone
    };
    *previous = None;
    Ok(outcome)
}

/// Whether two folder strings name the same folder, ignoring case, slash
/// direction and trailing separators — Windows paths compare that way.
pub fn same_folder(first: &str, second: &str) -> bool {
    let tidy = |folder: &str| folder.trim().replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase();
    tidy(first) == tidy(second)
}

/// The folder `race-overlay.exe` runs from, with the trailing backslash the
/// sim expects.
pub fn our_folder() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let folder = exe.parent()?.to_string_lossy().into_owned();
    Some(format!("{}\\", folder.trim_end_matches('\\')))
}

/// `NPClient64.dll` beside the exe, if it is there.
pub fn dll_beside_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dll = exe.parent()?.join(DLL_NAME);
    dll.is_file().then_some(dll)
}

/// Everything the settings page says about the link, as of the last
/// [`ensure`], [`release`] or [`inspect`].
#[derive(Debug, Clone, Default)]
pub struct LinkReport {
    /// What the registry value names now, if anything.
    pub registry: Option<String>,
    /// Whether that is this overlay's folder.
    pub ours: bool,
    /// Whether `NPClient64.dll` is beside the exe.
    pub dll_present: bool,
    /// Something worth telling the driver, such as a displaced install.
    pub notice: Option<String>,
    /// Why the link is not in place, verbatim from the system where it can be.
    pub error: Option<String>,
    /// Whether this call changed the registry. A sim already running read
    /// the old value at its start, so it needs a restart to see the new one.
    pub installed_now: bool,
}

impl LinkReport {
    /// Whether the sim can load the DLL from here.
    pub fn is_ready(&self) -> bool {
        self.ours && self.dll_present && self.error.is_none()
    }
}

/// Puts the link in place — the switch-on and every-start path.
///
/// The registry is not touched when the DLL is missing: pointing the sim at a
/// folder with no client in it would be worse than leaving it alone.
pub fn ensure(previous: &mut Option<String>) -> LinkReport {
    let store = Registry::natural_point();
    let Some(folder) = our_folder() else {
        return report(&store, Some("The overlay could not find its own folder.".to_owned()), None);
    };
    if dll_beside_exe().is_none() {
        return report(&store, Some(format!("{DLL_NAME} is missing beside race-overlay.exe")), None);
    }
    match install(&store, &folder, previous) {
        Ok(Install::Installed { displaced }) => {
            let notice = displaced.map(|displaced| format!("Replaced the TrackIR link that pointed at {displaced}"));
            LinkReport { installed_now: true, ..report(&store, None, notice) }
        }
        Ok(Install::AlreadyOurs) => report(&store, None, None),
        Err(error) => report(&store, Some(format!("{error:#}")), None),
    }
}

/// Takes the link down — the switch-off path.
pub fn release(previous: &mut Option<String>) -> LinkReport {
    let store = Registry::natural_point();
    let Some(folder) = our_folder() else {
        return report(&store, None, None);
    };
    match restore(&store, &folder, previous) {
        Ok(Restore::Restored) => report(&store, None, Some("Put the previous TrackIR link back".to_owned())),
        Ok(_) => report(&store, None, None),
        Err(error) => report(&store, Some(format!("{error:#}")), None),
    }
}

/// Reads the link's state without changing anything.
pub fn inspect() -> LinkReport {
    report(&Registry::natural_point(), None, None)
}

/// Builds a report from the store as it now reads.
fn report(store: &Registry, error: Option<String>, notice: Option<String>) -> LinkReport {
    let (registry, read_error) = match store.read() {
        Ok(registry) => (registry, None),
        Err(read) => (None, Some(format!("{read:#}"))),
    };
    let ours = registry
        .as_deref()
        .is_some_and(|folder| our_folder().is_some_and(|our_folder| same_folder(folder, &our_folder)));
    LinkReport {
        registry,
        ours,
        dll_present: dll_beside_exe().is_some(),
        notice,
        error: error.or(read_error),
        installed_now: false,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_host_mapping_is_findable_by_name_from_outside() {
        let _link = super::open_host().expect("the mapping opens");
        // SAFETY: `MAPPING_NAME_WIDE` is NUL-terminated and outlives the call.
        let found = unsafe {
            windows::Win32::System::Memory::OpenFileMappingW(
                windows::Win32::System::Memory::FILE_MAP_ALL_ACCESS.0,
                false,
                windows::core::PCWSTR(head_link::MAPPING_NAME_WIDE.as_ptr()),
            )
        };
        let handle = found.expect("the section keeps its name while the view lives");
        // SAFETY: a handle this test opened and closes exactly once.
        let _ = unsafe { windows::Win32::Foundation::CloseHandle(handle) };
    }

    use std::cell::RefCell;

    use super::*;

    /// A store in memory.
    #[derive(Debug, Default)]
    struct Fake(RefCell<Option<String>>);

    impl PathStore for Fake {
        fn read(&self) -> anyhow::Result<Option<String>> {
            Ok(self.0.borrow().clone())
        }

        fn write(&self, folder: &str) -> anyhow::Result<()> {
            *self.0.borrow_mut() = Some(folder.to_owned());
            Ok(())
        }

        fn remove(&self) -> anyhow::Result<()> {
            *self.0.borrow_mut() = None;
            Ok(())
        }
    }

    const OURS: &str = r"C:\Race Overlay\";
    const TRACKIR: &str = r"C:\Program Files (x86)\NaturalPoint\TrackIR5\";

    #[test]
    fn install_records_what_it_displaces_and_restore_puts_it_back() {
        let store = Fake(RefCell::new(Some(TRACKIR.to_owned())));
        let mut previous = None;
        let installed = install(&store, OURS, &mut previous).expect("the fake never fails");
        assert_eq!(installed, Install::Installed { displaced: Some(TRACKIR.to_owned()) });
        assert_eq!(previous.as_deref(), Some(TRACKIR));
        assert_eq!(store.0.borrow().as_deref(), Some(OURS));
        assert_eq!(restore(&store, OURS, &mut previous).expect("restores"), Restore::Restored);
        assert_eq!(store.0.borrow().as_deref(), Some(TRACKIR));
        assert_eq!(previous, None);
    }

    #[test]
    fn install_is_idempotent_whatever_the_slashes() {
        let store = Fake(RefCell::new(Some("c:/race overlay".to_owned())));
        let mut previous = Some(TRACKIR.to_owned());
        assert_eq!(install(&store, OURS, &mut previous).expect("reads"), Install::AlreadyOurs);
        assert_eq!(previous.as_deref(), Some(TRACKIR), "nothing was displaced, so nothing is forgotten");
    }

    #[test]
    fn a_link_re_pointed_by_another_tracker_is_reclaimed_and_remembered() {
        let store = Fake(RefCell::new(Some(OURS.to_owned())));
        let mut previous = Some(TRACKIR.to_owned());
        store.write(r"C:\opentrack\").expect("writes");
        let installed = install(&store, OURS, &mut previous).expect("installs");
        assert_eq!(installed, Install::Installed { displaced: Some(r"C:\opentrack\".to_owned()) });
        assert_eq!(previous.as_deref(), Some(r"C:\opentrack\"));
    }

    #[test]
    fn restore_without_a_previous_value_removes_ours() {
        let store = Fake::default();
        let mut previous = None;
        install(&store, OURS, &mut previous).expect("installs");
        assert_eq!(restore(&store, OURS, &mut previous).expect("restores"), Restore::Removed);
        assert_eq!(*store.0.borrow(), None);
    }

    #[test]
    fn restore_leaves_someone_elses_value_alone() {
        let store = Fake(RefCell::new(Some(TRACKIR.to_owned())));
        let mut previous = Some(r"C:\opentrack\".to_owned());
        assert_eq!(restore(&store, OURS, &mut previous).expect("reads"), Restore::LeftAlone);
        assert_eq!(store.0.borrow().as_deref(), Some(TRACKIR));
        assert_eq!(previous, None, "the stored value is cleared either way");
    }

    /// Writes, reads, installs over and restores a real registry store.
    fn exercise(store: &Registry) -> anyhow::Result<()> {
        assert_eq!(store.read()?, None);
        store.write(OURS)?;
        assert_eq!(store.read()?.as_deref(), Some(OURS));
        let mut previous = None;
        assert_eq!(install(store, OURS, &mut previous)?, Install::AlreadyOurs);
        assert_eq!(restore(store, OURS, &mut previous)?, Restore::Removed);
        assert_eq!(store.read()?, None);
        store.remove()?;
        Ok(())
    }

    #[test]
    fn the_real_registry_round_trips_in_a_scratch_key() {
        use windows::Win32::System::Registry::RegDeleteTreeW;

        // Never the NaturalPoint key: a throwaway key of this test's own,
        // removed afterwards whatever happens.
        let root = format!(r"Software\RaceOverlayTests\head-link-{}", std::process::id());
        let store = Registry { key: HSTRING::from(format!(r"{root}\NPClient Location")) };
        let result = exercise(&store);
        let root = HSTRING::from(root);
        // SAFETY: `root` is a live HSTRING naming this test's own key.
        let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &root) };
        result.expect("the scratch key behaves like the real one");
    }

    #[test]
    fn folders_compare_as_windows_paths() {
        assert!(same_folder(r"C:\A\B\", "c:/a/b"));
        assert!(!same_folder(r"C:\A\B\", r"C:\A\C\"));
    }
}

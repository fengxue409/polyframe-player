use semver::Version;
use std::{
    ffi::{c_void, OsString},
    mem::size_of,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    ptr::null_mut,
};
use windows::{
    core::{w, Interface, HSTRING},
    Win32::{
        Storage::FileSystem::{
            GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW, VS_FIXEDFILEINFO,
        },
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED, STGM_READ,
        },
        UI::Shell::{IShellLinkW, ShellLink, SLGP_RAWPATH},
    },
};

const NAME: &str = "PolyFrame Player（绿色版）.lnk";
const LEGACY_DESCRIPTION: &str = "PolyFrame Player 绿色版";
const VERSIONED_DESCRIPTION: &str = "PolyFrame Player 绿色版 v";

struct ComApartment;

impl ComApartment {
    fn new() -> windows::core::Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
        Ok(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn shell_link() -> windows::core::Result<IShellLinkW> {
    unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
}

fn read_link(link: &IShellLinkW, path: &Path) -> windows::core::Result<(String, PathBuf)> {
    let mut description = [0_u16; 1024];
    let mut target = vec![0_u16; 32_768];
    unsafe {
        link.cast::<IPersistFile>()?
            .Load(&HSTRING::from(path.as_os_str()), STGM_READ)?;
        link.GetDescription(&mut description)?;
        link.GetPath(&mut target, null_mut(), SLGP_RAWPATH.0 as u32)?;
    }
    let description = description.split(|&ch| ch == 0).next().unwrap_or_default();
    let target = target.split(|&ch| ch == 0).next().unwrap_or_default();
    Ok((
        String::from_utf16_lossy(description),
        OsString::from_wide(target).into(),
    ))
}

fn write_link(path: &Path, target: &Path, description: &str) -> windows::core::Result<()> {
    let link = shell_link()?;
    let exe = HSTRING::from(target.as_os_str());
    unsafe {
        link.SetPath(&exe)?;
        if let Some(parent) = target.parent() {
            link.SetWorkingDirectory(&HSTRING::from(parent.as_os_str()))?;
        }
        link.SetDescription(&HSTRING::from(description))?;
        link.SetIconLocation(&exe, 0)?;
        link.cast::<IPersistFile>()?
            .Save(&HSTRING::from(path.as_os_str()), true)
    }
}

fn executable_version(path: &Path) -> Option<Version> {
    let exe = HSTRING::from(path.as_os_str());
    unsafe {
        let size = GetFileVersionInfoSizeW(&exe, None);
        if size == 0 {
            return None;
        }
        let mut bytes = vec![0_u8; size as usize];
        GetFileVersionInfoW(&exe, None, size, bytes.as_mut_ptr().cast()).ok()?;
        let mut value: *mut c_void = null_mut();
        let mut length = 0;
        if !VerQueryValueW(bytes.as_ptr().cast(), w!("\\"), &mut value, &mut length).as_bool()
            || value.is_null()
            || (length as usize) < size_of::<VS_FIXEDFILEINFO>()
        {
            return None;
        }
        let info = value.cast::<VS_FIXEDFILEINFO>().read_unaligned();
        Some(Version::new(
            (info.dwFileVersionMS >> 16).into(),
            (info.dwFileVersionMS & 0xffff).into(),
            (info.dwFileVersionLS >> 16).into(),
        ))
    }
}

fn release_filename_version(path: &Path) -> Option<Version> {
    let stem = path.file_stem()?.to_str()?;
    let version = stem
        .strip_prefix("PolyFrame.Player.")
        .or_else(|| stem.strip_prefix("PolyFrame Player "))?;
    Version::parse(version).ok()
}

pub fn ensure(desktop: &Path, target: &Path, version: &Version) -> Result<(), String> {
    std::fs::create_dir_all(desktop).map_err(crate::error)?;
    let _apartment = ComApartment::new().map_err(crate::error)?;
    let path = desktop.join(NAME);
    let description = format!("{VERSIONED_DESCRIPTION}{version}");
    if path.exists() {
        let link = shell_link().map_err(crate::error)?;
        let (previous_description, previous_target) =
            read_link(&link, &path).map_err(crate::error)?;
        let tagged_version = previous_description
            .strip_prefix(VERSIONED_DESCRIPTION)
            .and_then(|value| Version::parse(value).ok());
        // 只维护应用创建的绿色版快捷方式，识别迁移前使用的描述。
        if previous_description != LEGACY_DESCRIPTION && tagged_version.is_none() {
            return Ok(());
        }
        let same_target = previous_target
            .to_string_lossy()
            .eq_ignore_ascii_case(&target.to_string_lossy());
        if same_target && previous_description == description {
            return Ok(());
        }
        // 同路径更新或回退时刷新描述，目标丢失时让当前绿色版修复快捷方式。
        if !same_target && previous_target.is_file() {
            let previous_version = tagged_version
                .or_else(|| executable_version(&previous_target))
                .or_else(|| release_filename_version(&previous_target));
            if previous_version.is_some_and(|previous| previous.cmp_precedence(version).is_ge()) {
                return Ok(());
            }
        }
    }
    write_link(&path, target, &description).map_err(crate::error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, time::SystemTime};

    #[test]
    fn maintains_one_shortcut_across_portable_versions() {
        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("polyframe-shortcut-{nonce}"));
        fs::create_dir(&root).unwrap();
        let desktop = root.join("测试桌面");
        let link_path = desktop.join(NAME);
        let old = root.join("PolyFrame.Player.0.2.0.exe");
        let current = root.join("PolyFrame.Player.exe");
        let another = root.join("PolyFrame Player copy.exe");
        for target in [&old, &current, &another] {
            fs::write(target, []).unwrap();
        }
        let older = Version::new(0, 2, 0);
        let newer = Version::new(0, 2, 1);
        let _apartment = ComApartment::new().unwrap();
        let read = || read_link(&shell_link().unwrap(), &link_path).unwrap();

        ensure(&desktop, &old, &older).unwrap();
        assert_eq!(
            read(),
            (format!("{VERSIONED_DESCRIPTION}{older}"), old.clone())
        );
        write_link(&link_path, &old, LEGACY_DESCRIPTION).unwrap();
        ensure(&desktop, &current, &newer).unwrap();
        assert_eq!(
            read(),
            (format!("{VERSIONED_DESCRIPTION}{newer}"), current.clone())
        );
        let saved_at = fs::metadata(&link_path).unwrap().modified().unwrap();
        ensure(&desktop, &current, &newer).unwrap();
        ensure(&desktop, &old, &older).unwrap();
        ensure(&desktop, &another, &newer).unwrap();
        assert_eq!(read().1, current);
        assert_eq!(
            fs::metadata(&link_path).unwrap().modified().unwrap(),
            saved_at
        );
        assert_eq!(fs::read_dir(&desktop).unwrap().count(), 1);

        // 旧 Tauri 便携包没有 PE 版本资源，仍能从正式包名识别版本。
        write_link(&link_path, &old, LEGACY_DESCRIPTION).unwrap();
        ensure(&desktop, &another, &Version::new(0, 1, 0)).unwrap();
        assert_eq!(read().1, old);

        write_link(
            &link_path,
            &current,
            &format!("{VERSIONED_DESCRIPTION}{newer}"),
        )
        .unwrap();
        fs::remove_file(&current).unwrap();
        ensure(&desktop, &old, &older).unwrap();
        assert_eq!(read().1, old);

        write_link(&link_path, &another, "手动创建的快捷方式").unwrap();
        ensure(&desktop, &old, &older).unwrap();
        assert_eq!(read(), ("手动创建的快捷方式".into(), another.clone()));

        fs::remove_file(&link_path).unwrap();
        fs::remove_file(&old).unwrap();
        fs::remove_file(&another).unwrap();
        fs::remove_dir(&desktop).unwrap();
        fs::remove_dir(&root).unwrap();
    }
}

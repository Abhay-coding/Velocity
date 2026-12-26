//! What may be cleaned, and what never is. The places and their limits follow Out of Windows by Harshul1484
//! (MIT, see THIRD-PARTY-NOTICES.md).
use std::path::{Component, Path, PathBuf, Prefix};

use windows::{
    core::GUID,
    Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{
            FOLDERID_Contacts, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Favorites, FOLDERID_Links, FOLDERID_LocalAppData,
            FOLDERID_LocalAppDataLow, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Profile, FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86,
            FOLDERID_Public, FOLDERID_RoamingAppData, FOLDERID_SavedGames, FOLDERID_SkyDrive, FOLDERID_UserProfiles, FOLDERID_Videos, FOLDERID_Windows,
            SHGetKnownFolderPath, KF_FLAG_DEFAULT,
        },
    },
};

pub(super) const GROUPS: [&str; 6] = ["Temporary files", "Windows", "Browsers", "Apps", "Developer tools", "Logs and crash reports"];

/// Where Windows keeps things on this PC. Tests use a made-up one.
#[derive(Clone, Default)]
pub(crate) struct Places {
    pub local: PathBuf,
    pub roaming: PathBuf,
    pub low: PathBuf,
    pub profile: PathBuf,
    pub windows: PathBuf,
    pub program_data: PathBuf,
    /// Programs, and the folder of all users.
    pub system: Vec<PathBuf>,
    /// Documents, pictures, OneDrive and so on.
    pub personal: Vec<PathBuf>,
    /// Absent in tests, which must not see the real one.
    pub recycle_bin: bool,
}

fn known(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let text = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let path = text.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(text.0 as _));
        path.filter(|path| path.is_absolute())
    }
}

impl Places {
    #[cfg_attr(feature = "desktop-acceptance", allow(dead_code))]
    pub(super) fn here() -> Option<Self> {
        let personal = [
            &FOLDERID_Desktop, &FOLDERID_Documents, &FOLDERID_Downloads, &FOLDERID_Pictures, &FOLDERID_Music, &FOLDERID_Videos, &FOLDERID_Favorites,
            &FOLDERID_SavedGames, &FOLDERID_Contacts, &FOLDERID_Links, &FOLDERID_SkyDrive, &FOLDERID_Public,
        ];
        let clouds = ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"].iter().filter_map(std::env::var_os).map(PathBuf::from);
        Some(Self {
            local: known(&FOLDERID_LocalAppData)?,
            roaming: known(&FOLDERID_RoamingAppData)?,
            low: known(&FOLDERID_LocalAppDataLow)?,
            profile: known(&FOLDERID_Profile)?,
            windows: known(&FOLDERID_Windows)?,
            program_data: known(&FOLDERID_ProgramData)?,
            system: [&FOLDERID_ProgramFiles, &FOLDERID_ProgramFilesX86].into_iter().filter_map(known).collect(),
            personal: personal.into_iter().filter_map(known).chain(clouds.filter(|path| path.is_absolute())).collect(),
            recycle_bin: true,
        }.with_users())
    }

    fn with_users(mut self) -> Self {
        // Everybody's folder can only be a parent, never the inside of a clean-up.
        if let Some(users) = known(&FOLDERID_UserProfiles) {
            self.system.push(users.join("Default"));
        }
        self
    }

    /// "{Local}\Temp" as a real path. An unknown word never becomes a broader folder.
    pub(super) fn expand(&self, template: &str) -> Option<PathBuf> {
        let (word, rest) = template.strip_prefix('{')?.split_once('}')?;
        let base = match word {
            "Local" => &self.local,
            "Roaming" => &self.roaming,
            "Low" => &self.low,
            "Profile" => &self.profile,
            "Windows" => &self.windows,
            "ProgramData" => &self.program_data,
            _ => return None,
        };
        let rest = rest.strip_prefix('\\').filter(|rest| !rest.is_empty())?;
        (!base.as_os_str().is_empty()).then(|| base.join(rest))
    }

    /// Keys, passwords, wallets, models and virtual machines.
    fn secrets(&self) -> Vec<PathBuf> {
        const PROFILE: [&str; 13] = [
            ".ssh", ".gnupg", ".aws", ".azure", ".kube", ".docker", r".config\gcloud", ".claude", ".codex", ".cursor", ".ollama", ".lmstudio", r".cargo\bin",
        ];
        const ROAMING: [&str; 16] = [
            r"Microsoft\Protect", r"Microsoft\Credentials", r"Microsoft\Crypto", r"Microsoft\SystemCertificates", "gnupg", "Bitwarden", "KeePass", "Electrum", "Bitcoin",
            "Ethereum", "Exodus", "Ledger Live", "Claude", r"Code\User", r"Cursor\User", "Velocity",
        ];
        const LOCAL: [&str; 7] = [r"Microsoft\Credentials", r"Microsoft\Vault", "1Password", "KeePassXC", "AnthropicClaude", "Docker", "Velocity"];
        let under = |base: &Path, names: &[&str]| names.iter().map(|name| base.join(name)).collect::<Vec<_>>();
        let mut list = under(&self.profile, &PROFILE);
        list.push(self.profile.join(".rustup"));
        list.push(self.profile.join("OpenVPN"));
        list.extend(under(&self.roaming, &ROAMING));
        list.extend(under(&self.local, &LOCAL));
        list
    }

    /// True when the inside of this folder may be cleaned.
    pub(super) fn allows(&self, root: &Path) -> bool {
        let on_drive = matches!(root.components().next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)));
        let plain = root.components().all(|part| !matches!(part, Component::ParentDir | Component::CurDir));
        // Drive, root and at least two folders.
        if !on_drive || !plain || root.components().count() < 4 {
            return false;
        }
        let secrets = self.secrets();
        let mut keep = vec![&self.local, &self.roaming, &self.low, &self.profile, &self.windows, &self.program_data];
        keep.extend(self.system.iter().chain(&self.personal).chain(&secrets));
        let shared = [self.local.join("Microsoft"), self.local.join("Packages"), self.roaming.join("Microsoft"), self.local.join("Programs")];
        keep.extend(&shared);
        // Never one of these, and never something that contains one.
        if keep.iter().any(|place| !place.as_os_str().is_empty() && inside(place, root)) {
            return false;
        }
        if self.personal.iter().chain(&secrets).any(|place| inside(root, place)) {
            return false;
        }
        let reports = self.program_data.join(r"Microsoft\Windows\WER");
        let open = [self.windows.join("Temp"), self.windows.join("Minidump"), reports.join("ReportArchive"), reports.join("ReportQueue")];
        let system = [&self.windows, &self.program_data];
        !system.into_iter().chain(&self.system).any(|place| inside(root, place)) || open.iter().any(|place| inside(root, place))
    }
}

/// Equal, or somewhere below.
pub(super) fn inside(path: &Path, parent: &Path) -> bool {
    let (mut path, mut parent) = (path.components(), parent.components());
    if parent.clone().next().is_none() {
        return false;
    }
    parent.all(|part| path.next().is_some_and(|other| other.as_os_str().to_string_lossy().to_lowercase() == part.as_os_str().to_string_lossy().to_lowercase()))
}

/// A star at the start, the end or in between.
pub(super) fn matches(pattern: &str, name: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == name,
        Some((start, end)) => name.len() >= start.len() + end.len() && name.starts_with(start) && name.ends_with(end),
    }
}

/// Virtual disks, password files, mail, keys, wallets and what browsers remember. No rule removes them.
pub(super) fn precious(name: &str) -> bool {
    const NAMES: [&str; 40] = [
        "*.vhd", "*.vhdx", "*.avhdx", "*.vmdk", "*.vdi", "*.qcow2", "*.kdbx", "*.kdb", "*.1pux", "*.opvault", "*.pst", "*.ost", "*.pfx", "*.p12", "*.pem",
        "*.key", "*.ppk", "*.gpg", "*.jks", "*.keystore", "id_rsa*", "id_dsa*", "id_ecdsa*", "id_ed25519*", "*.ovpn", "*.wallet", "wallet.dat", "login data",
        "login data for account", "cookies", "web data", "history", "bookmarks", "local state", "key4.db", "logins.json", "cert9.db", "places.sqlite",
        "cookies.sqlite", "formhistory.sqlite",
    ];
    let name = name.to_lowercase();
    NAMES.iter().any(|pattern| matches(pattern, &name))
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Rule {
    pub id: String,
    pub name: String,
    pub group: usize,
    /// One line for the list.
    pub note: String,
    /// "{profile}" in the middle stands for every folder that holds the marker.
    pub roots: Vec<String>,
    pub marker: &'static str,
    pub only: &'static [&'static str],
    pub skip: &'static [&'static str],
    /// Folders are not entered below this depth.
    pub depth: Option<usize>,
    /// Newer files stay.
    pub hours: u64,
    pub on: bool,
    pub admin: bool,
    /// Programs that must be closed.
    pub apps: Vec<&'static str>,
    pub app: &'static str,
    pub bin: bool,
}

fn rule(id: &str, group: usize, name: &str, note: &str, roots: &[&str]) -> Rule {
    Rule { id: id.into(), name: name.into(), group, note: note.into(), roots: roots.iter().map(|root| root.to_string()).collect(), on: true, ..Rule::default() }
}

const BROWSER_NOTE: &str = "Copies of pages and pictures. Passwords, history and open tabs stay";
const APP_NOTE: &str = "Pictures and pages the app loads again. You stay signed in";

fn chromium(id: &str, name: &'static str, base: &str, apps: &[&'static str]) -> Rule {
    let mut roots = Vec::new();
    for cache in ["Cache", "Code Cache", "GPUCache"] {
        roots.push(format!(r"{base}\{{profile}}\{cache}"));
    }
    for cache in ["ShaderCache", "GrShaderCache", "GraphiteDawnCache"] {
        roots.push(format!(r"{base}\{cache}"));
    }
    Rule { roots, marker: "Preferences", apps: apps.to_vec(), app: name, ..rule(id, 2, name, BROWSER_NOTE, &[]) }
}

fn electron(id: &str, name: &'static str, base: &str, more: &[&str], apps: &[&'static str]) -> Rule {
    let roots = ["Cache", "Code Cache", "GPUCache"].iter().chain(more).map(|cache| format!(r"{base}\{cache}")).collect();
    Rule { roots, apps: apps.to_vec(), app: name, ..rule(id, 3, name, APP_NOTE, &[]) }
}

pub(crate) fn rules() -> Vec<Rule> {
    let mut list = vec![
        Rule { hours: 24, ..rule("temp", 0, "Leftovers of apps", "Working files of apps and installers. Files from the last day stay", &[r"{Local}\Temp"]) },
        Rule { hours: 24, admin: true, ..rule("windows-temp", 0, "Leftovers of Windows", "Working files of updates and services. Files from the last day stay", &[r"{Windows}\Temp"]) },
        Rule { on: false, bin: true, ..rule("recycle-bin", 0, "Recycle Bin", "Everything you deleted. After this it cannot be put back", &[]) },
        rule(
            "shaders", 1, "Graphics cache", "Games and apps build it again. The first start can take a little longer",
            &[
                r"{Local}\D3DSCache", r"{Local}\NVIDIA\DXCache", r"{Local}\NVIDIA\GLCache", r"{Low}\NVIDIA\PerDriverVersion\DXCache", r"{Low}\NVIDIA\PerDriverVersion\GLCache",
                r"{Local}\AMD\DxCache", r"{Local}\AMD\DxcCache", r"{Local}\AMD\Dx9Cache", r"{Local}\AMD\GLCache", r"{Local}\AMD\VkCache", r"{Low}\Intel\ShaderCache",
                r"{Local}\Intel\ShaderCache",
            ],
        ),
        Rule {
            hours: 24, skip: &["content.outlook", "content.mso"],
            ..rule("web-cache", 1, "Web cache of Windows", "Copies of pages that Windows and older apps loaded", &[r"{Local}\Microsoft\Windows\INetCache"])
        },
        Rule {
            on: false, only: &["thumbcache_*.db"], depth: Some(1),
            ..rule("thumbnails", 1, "Thumbnails of Windows", "Windows makes them again when you open a folder", &[r"{Local}\Microsoft\Windows\Explorer"])
        },
        chromium("chrome", "Google Chrome", r"{Local}\Google\Chrome\User Data", &["chrome.exe"]),
        chromium("chrome-beta", "Chrome Beta", r"{Local}\Google\Chrome Beta\User Data", &["chrome.exe"]),
        chromium("chrome-canary", "Chrome Canary", r"{Local}\Google\Chrome SxS\User Data", &["chrome.exe"]),
        chromium("chromium", "Chromium", r"{Local}\Chromium\User Data", &["chrome.exe", "chromium.exe"]),
        chromium("edge", "Microsoft Edge", r"{Local}\Microsoft\Edge\User Data", &["msedge.exe"]),
        chromium("brave", "Brave", r"{Local}\BraveSoftware\Brave-Browser\User Data", &["brave.exe"]),
        chromium("vivaldi", "Vivaldi", r"{Local}\Vivaldi\User Data", &["vivaldi.exe"]),
        Rule {
            apps: vec!["opera.exe"], app: "Opera",
            ..rule("opera", 2, "Opera", BROWSER_NOTE, &[
                r"{Local}\Opera Software\Opera Stable\Cache", r"{Local}\Opera Software\Opera Stable\Code Cache", r"{Local}\Opera Software\Opera Stable\GPUCache",
                r"{Local}\Opera Software\Opera GX Stable\Cache", r"{Local}\Opera Software\Opera GX Stable\Code Cache", r"{Local}\Opera Software\Opera GX Stable\GPUCache",
            ])
        },
        Rule {
            marker: "cache2", apps: vec!["firefox.exe"], app: "Firefox",
            ..rule("firefox", 2, "Firefox", BROWSER_NOTE, &[
                r"{Local}\Mozilla\Firefox\Profiles\{profile}\cache2", r"{Local}\Mozilla\Firefox\Profiles\{profile}\startupCache", r"{Local}\Mozilla\Firefox\Profiles\{profile}\thumbnails",
            ])
        },
        electron("discord", "Discord", r"{Roaming}\discord", &[], &["discord.exe"]),
        electron("discord-ptb", "Discord PTB", r"{Roaming}\discordptb", &[], &["discordptb.exe"]),
        electron("discord-canary", "Discord Canary", r"{Roaming}\discordcanary", &[], &["discordcanary.exe"]),
        electron("slack", "Slack", r"{Roaming}\Slack", &[], &["slack.exe"]),
        electron("teams-classic", "Microsoft Teams classic", r"{Roaming}\Microsoft\Teams", &[], &["teams.exe"]),
        Rule {
            roots: ["Cache", "Code Cache", "GPUCache"].iter().map(|cache| format!(r"{{Local}}\Packages\MSTeams_8wekyb3d8bbwe\LocalCache\Microsoft\MSTeams\EBWebView\{{profile}}\{cache}")).collect(),
            marker: "Preferences", apps: vec!["ms-teams.exe"], app: "Microsoft Teams", ..rule("teams", 3, "Microsoft Teams", APP_NOTE, &[])
        },
        electron("vscode", "Visual Studio Code", r"{Roaming}\Code", &["CachedData", "CachedExtensionVSIXs"], &["code.exe"]),
        electron("vscode-insiders", "VS Code Insiders", r"{Roaming}\Code - Insiders", &["CachedData", "CachedExtensionVSIXs"], &["code - insiders.exe"]),
        electron("cursor", "Cursor", r"{Roaming}\Cursor", &["CachedData", "CachedExtensionVSIXs"], &["cursor.exe"]),
        Rule {
            apps: vec!["spotify.exe"], app: "Spotify",
            ..rule("spotify", 3, "Spotify", "Pages and pictures. Downloaded songs stay", &[r"{Local}\Spotify\Browser\Cache", r"{Local}\Spotify\Browser\GPUCache"])
        },
        Rule { apps: vec!["steam.exe"], app: "Steam", ..rule("steam", 3, "Steam", "Pages of the shop. Games stay", &[r"{Local}\Steam\htmlcache"]) },
        Rule {
            apps: vec!["epicgameslauncher.exe"], app: "the Epic Games Launcher",
            ..rule("epic", 3, "Epic Games Launcher", "Pages of the shop. Games stay", &[
                r"{Local}\EpicGamesLauncher\Saved\webcache", r"{Local}\EpicGamesLauncher\Saved\webcache_4147", r"{Local}\EpicGamesLauncher\Saved\webcache_4430",
            ])
        },
        Rule { apps: vec!["battle.net.exe"], app: "Battle.net", ..rule("battle-net", 3, "Battle.net", "Pages of the shop. Games stay", &[r"{Local}\Battle.net\BrowserCaches"]) },
        Rule {
            apps: vec!["photoshop.exe", "lightroom.exe", "bridge.exe"], app: "Photoshop, Lightroom and Bridge",
            ..rule("camera-raw", 3, "Adobe Camera Raw", "Previews that are made again. Photos and edits stay", &[r"{Local}\Adobe\CameraRaw\Cache"])
        },
        Rule {
            on: false, apps: vec!["adobe premiere pro.exe", "afterfx.exe", "adobe media encoder.exe"], app: "the Adobe video apps",
            ..rule("adobe-media", 3, "Adobe video previews", "Made again when you open a project, which can take long", &[r"{Roaming}\Adobe\Common\Media Cache Files", r"{Roaming}\Adobe\Common\Media Cache"])
        },
        rule("npm", 4, "npm", "Downloaded again when a project needs it", &[r"{Local}\npm-cache\_cacache", r"{Local}\npm-cache\_logs"]),
        rule("yarn", 4, "Yarn", "Downloaded again when a project needs it", &[r"{Local}\Yarn\Cache"]),
        rule("pip", 4, "pip", "Downloaded again when a project needs it", &[r"{Local}\pip\cache"]),
        rule("nuget", 4, "NuGet", "Lists of packages. Installed packages stay", &[r"{Local}\NuGet\v3-cache", r"{Local}\NuGet\plugins-cache"]),
        rule("go", 4, "Go", "Results of earlier builds. The next build takes longer", &[r"{Local}\go-build"]),
        rule("cargo", 4, "Cargo", "Downloaded again when a project needs it", &[r"{Profile}\.cargo\registry\cache"]),
        rule("electron", 4, "Electron", "Downloaded again when a project needs it", &[r"{Local}\electron\Cache", r"{Local}\electron-builder\Cache"]),
        rule("node-gyp", 4, "node-gyp", "Downloaded again when a project needs it", &[r"{Local}\node-gyp\Cache"]),
        rule("composer", 4, "Composer", "Downloaded again when a project needs it", &[r"{Local}\Composer\files", r"{Local}\Composer\repo", r"{Local}\Composer\vcs"]),
        rule("typescript", 4, "TypeScript", "Descriptions of packages that editors load again", &[r"{Local}\Microsoft\TypeScript"]),
        rule("golangci", 4, "golangci-lint", "Results of earlier checks", &[r"{Local}\golangci-lint"]),
        Rule { on: false, apps: vec!["java.exe", "javaw.exe"], app: "Java", ..rule("gradle", 4, "Gradle", "Downloaded again, which can take long", &[r"{Profile}\.gradle\caches"]) },
        Rule {
            on: false, marker: "caches", apps: vec!["idea64.exe", "pycharm64.exe", "webstorm64.exe", "clion64.exe", "rider64.exe", "goland64.exe", "phpstorm64.exe", "rustrover64.exe"],
            app: "the JetBrains apps",
            ..rule("jetbrains", 4, "JetBrains", "The next start of a project takes longer", &[r"{Local}\JetBrains\{profile}\caches", r"{Local}\JetBrains\{profile}\index"])
        },
        rule("error-reports", 5, "Error reports", "Reports about apps that stopped working", &[r"{Local}\Microsoft\Windows\WER\ReportArchive", r"{Local}\Microsoft\Windows\WER\ReportQueue"]),
        Rule {
            admin: true,
            ..rule("system-error-reports", 5, "Error reports of Windows", "Reports about Windows itself", &[r"{ProgramData}\Microsoft\Windows\WER\ReportArchive", r"{ProgramData}\Microsoft\Windows\WER\ReportQueue"])
        },
        Rule { on: false, ..rule("crash-dumps", 5, "Crash files of apps", "Only useful when you are looking for the cause of a crash", &[r"{Local}\CrashDumps"]) },
        Rule { on: false, admin: true, ..rule("minidumps", 5, "Crash files of Windows", "Only useful when you are looking for the cause of a blue screen", &[r"{Windows}\Minidump"]) },
    ];
    list.sort_by_key(|rule| rule.group);
    list
}

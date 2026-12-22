//! What Chromium needs from the operating system.

/// The command that installs Chromium's libraries on the distribution
/// /etc/os-release describes.
#[cfg(target_os = "linux")]
fn install_command(os_release: &str) -> Option<String> {
    let field = |key: &str| {
        os_release
            .lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
            .map(|v| v.trim_matches('"').to_string())
            .unwrap_or_default()
    };
    let ids = format!("{} {}", field("ID"), field("ID_LIKE"));
    let is = |names: &[&str]| ids.split(' ').any(|id| names.contains(&id));
    if is(&["debian", "ubuntu"]) {
        // these releases renamed the packages for 64-bit time
        let major = field("VERSION_ID").split('.').next()?.parse().unwrap_or(99);
        let t64 = if major >= if is(&["ubuntu"]) { 24 } else { 13 } {
            "t64"
        } else {
            ""
        };
        return Some(format!(
            "sudo apt-get install -y libnss3 libatk-bridge2.0-0{t64} libcups2{t64} libasound2{t64} \
             libgbm1 libxkbcommon0 libxcomposite1 libxdamage1 libxfixes3 libxrandr2 libpango-1.0-0 libcairo2"
        ));
    }
    let command = if is(&["fedora", "rhel", "centos"]) {
        "sudo dnf install -y nss at-spi2-atk cups-libs alsa-lib mesa-libgbm libxkbcommon \
         libXcomposite libXdamage libXfixes libXrandr pango cairo"
    } else if is(&["arch"]) {
        "sudo pacman -S --needed nss at-spi2-core libcups alsa-lib mesa libxkbcommon \
         libxcomposite libxdamage libxfixes libxrandr pango cairo"
    } else if is(&["suse", "opensuse"]) {
        "sudo zypper install -y mozilla-nss libatk-bridge-2_0-0 libcups2 libasound2 libgbm1 \
         libxkbcommon0 libXcomposite1 libXdamage1 libXfixes3 libXrandr2 libpango-1_0-0 libcairo2 dejavu-fonts"
    } else {
        return None;
    };
    Some(command.into())
}

/// Advice to add to the error when Chromium's library doesn't load.
pub fn missing_library_hint() -> String {
    #[cfg(target_os = "linux")]
    {
        let os = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
        if let Some(c) = install_command(&os) {
            return format!("\nIt needs some system libraries. This installs them:\n  {c}");
        }
    }
    String::new()
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::install_command;

    #[test]
    fn packages_follow_the_distribution() {
        let has = |os: &str, want: &str| {
            let c = install_command(os).unwrap();
            assert!(c.contains(want), "{os}: {c}");
        };
        has(
            "ID=ubuntu\nID_LIKE=debian\nVERSION_ID=\"24.04\"",
            "libasound2t64 ",
        );
        has(
            "ID=ubuntu\nID_LIKE=debian\nVERSION_ID=\"22.04\"",
            "libasound2 ",
        );
        has("ID=debian\nVERSION_ID=\"12\"", "libasound2 ");
        has(
            "ID=linuxmint\nID_LIKE=\"ubuntu debian\"\nVERSION_ID=\"22\"",
            "apt-get",
        );
        has("ID=fedora\nVERSION_ID=43", "dnf");
        has("ID=\"opensuse-leap\"\nID_LIKE=\"suse opensuse\"", "zypper");
        has("ID=arch", "pacman");
        assert_eq!(install_command("ID=nixos"), None);
    }
}

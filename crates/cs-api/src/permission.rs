//! What a site may use only with the user's leave.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Permission {
    Camera,
    Microphone,
    Screen,
    Location,
    Notifications,
    Clipboard,
    Midi,
    LocalNetwork,
    EmbeddedStorage,
    ManyDownloads,
}

impl Permission {
    pub const ALL: [Permission; 10] = [
        Permission::Camera,
        Permission::Microphone,
        Permission::Screen,
        Permission::Location,
        Permission::Notifications,
        Permission::Clipboard,
        Permission::Midi,
        Permission::LocalNetwork,
        Permission::EmbeddedStorage,
        Permission::ManyDownloads,
    ];

    /// A word for files and scripts.
    pub fn name(self) -> &'static str {
        match self {
            Permission::Camera => "camera",
            Permission::Microphone => "microphone",
            Permission::Screen => "screen",
            Permission::Location => "location",
            Permission::Notifications => "notifications",
            Permission::Clipboard => "clipboard",
            Permission::Midi => "midi",
            Permission::LocalNetwork => "local-network",
            Permission::EmbeddedStorage => "embedded-storage",
            Permission::ManyDownloads => "many-downloads",
        }
    }

    pub fn from_name(name: &str) -> Option<Permission> {
        Permission::ALL.into_iter().find(|p| p.name() == name)
    }

    /// What it allows, after "This site wants to".
    pub fn allows(self) -> &'static str {
        match self {
            Permission::Camera => "use your camera",
            Permission::Microphone => "use your microphone",
            Permission::Screen => "see your screen",
            Permission::Location => "know your location",
            Permission::Notifications => "send you notifications",
            Permission::Clipboard => "read your clipboard",
            Permission::Midi => "use and reprogram your MIDI devices",
            Permission::LocalNetwork => "reach devices and programs on your network",
            Permission::EmbeddedStorage => "use its cookies inside another site",
            Permission::ManyDownloads => "save several files",
        }
    }
}

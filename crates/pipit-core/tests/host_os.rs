use pipit_core::{HostAppearance, HostColor, HostOs, RgbColor};

#[test]
fn recognizes_distributions_and_product_overrides() {
    for (output, expected) in [
        ("Linux\nID=ubuntu\n", HostOs::Ubuntu),
        ("Linux\nID=debian\n", HostOs::Debian),
        ("Linux\nID=alpine\n", HostOs::Alpine),
        ("Linux\nID=centos\n", HostOs::CentOs),
        ("Linux\nID=fedora\n", HostOs::Fedora),
        ("Linux\nID=arch\n", HostOs::Arch),
        ("Linux\nID=rocky\n", HostOs::Rocky),
        ("Linux\nID=almalinux\n", HostOs::Alma),
        ("Linux\nID=opensuse-tumbleweed\n", HostOs::OpenSuse),
        ("Linux\nID=fnos\n", HostOs::FnOs),
        ("Linux\nID=debian\nPIPIT_SYSTEM=fnos\n", HostOs::FnOs),
        ("Linux\nID=debian\nPIPIT_SYSTEM=proxmox\n", HostOs::Proxmox),
        (
            "Linux\nID=debian\nPIPIT_SYSTEM=openmediavault\n",
            HostOs::OpenMediaVault,
        ),
        ("Linux\nPIPIT_SYSTEM=synology\n", HostOs::Synology),
        ("FreeBSD\nPIPIT_SYSTEM=truenas\n", HostOs::TrueNas),
        ("Linux\nID=debian\nPIPIT_SYSTEM=truenas\n", HostOs::TrueNas),
        ("Linux\nPIPIT_SYSTEM=unraid\n", HostOs::Unraid),
        ("Linux\nID=openwrt\n", HostOs::OpenWrt),
        ("Linux\nID=immortalwrt\n", HostOs::ImmortalWrt),
        ("FreeBSD\n", HostOs::FreeBsd),
        ("Darwin\n", HostOs::MacOs),
        (
            "Microsoft Windows [Version 10.0.26100.1]\r\n",
            HostOs::Windows,
        ),
        ("Linux\nID=unknown\n", HostOs::Linux),
        (
            "Login banner\nPIPIT_KERNEL=Linux\nID=\"debian\"\n",
            HostOs::Debian,
        ),
    ] {
        assert_eq!(HostOs::from_ssh_probe(output), Some(expected), "{output}");
    }
    for output in ["", "Permission denied", "Welcome to Debian", "NAME=Windows"] {
        assert_eq!(HostOs::from_ssh_probe(output), None, "{output}");
    }
}

#[test]
fn icon_preferences_round_trip_and_default_to_automatic() {
    assert_eq!(
        serde_json::from_str::<HostAppearance>("{}").unwrap(),
        HostAppearance {
            color: HostColor::None,
            icon: None,
        }
    );
    for system in HostOs::ALL {
        let appearance = HostAppearance {
            color: HostColor::None,
            icon: Some(system),
        };
        let json = serde_json::to_string(&appearance).unwrap();
        assert_eq!(
            serde_json::from_str::<HostAppearance>(&json).unwrap(),
            appearance
        );
    }
    assert_eq!(serde_json::to_string(&HostOs::MacOs).unwrap(), "\"mac-os\"");
    assert_eq!(
        serde_json::to_string(&HostOs::Windows).unwrap(),
        "\"windows\""
    );
}

#[test]
fn host_color_serializes_backwards_compatibly_across_all_three_modes() {
    let custom = RgbColor::new(214, 63, 75);
    assert_eq!(serde_json::to_string(&HostColor::None).unwrap(), "null");
    assert_eq!(
        serde_json::to_string(&HostColor::Theme).unwrap(),
        "\"theme\""
    );
    assert_eq!(
        serde_json::to_string(&HostColor::Custom(custom)).unwrap(),
        r#"{"r":214,"g":63,"b":75}"#
    );
    assert_eq!(
        serde_json::from_str::<HostAppearance>(r#"{"color":null}"#)
            .unwrap()
            .color,
        HostColor::None
    );
    assert_eq!(
        serde_json::from_str::<HostAppearance>(r#"{"color":"none"}"#)
            .unwrap()
            .color,
        HostColor::None
    );
    assert_eq!(
        serde_json::from_str::<HostAppearance>(r#"{"color":"theme"}"#)
            .unwrap()
            .color,
        HostColor::Theme
    );
    assert_eq!(
        serde_json::from_str::<HostAppearance>(r#"{"color":{"r":214,"g":63,"b":75}}"#)
            .unwrap()
            .color,
        HostColor::Custom(custom)
    );
}

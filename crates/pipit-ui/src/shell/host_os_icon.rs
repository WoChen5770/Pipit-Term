use pipit_core::HostOs;

// Small monochrome marks keep the distribution identifiable at list-row size.
pub(super) fn host_os_svg(system: Option<HostOs>) -> Option<&'static [u8]> {
    match system? {
        HostOs::Debian => Some(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M17.9 19.4c-2.4 2.2-6.9 2-9.8.1C4.4 17 3.2 11.6 5.2 7.7 7.4 3.3 13 1.7 17 4.2c3.3 2.1 4 6.5 1.9 9.3-1.7 2.3-5.5 2.8-7.7 1-1.8-1.4-1.8-4.1-.2-5.3 1.2-1 3.2-.7 3.8.6.5 1.1-.2 2.2-1.3 2.2.3-.6.1-1.1-.4-1.2-.6-.1-1 .5-.7 1.2.5 1.2 2.4 1.3 3.3.1 1.3-1.7.5-4.3-1.4-5.2-2.6-1.2-5.7.3-6.6 2.9-1.2 3.5.8 7.6 4.2 9.1 2 .9 4.3 1 6 .5z"/></svg>"#),
        HostOs::Ubuntu => Some(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="5.4" fill="none" stroke="black" stroke-width="2.6"/><circle cx="12" cy="2.5" r="2"/><circle cx="3.8" cy="16.8" r="2"/><circle cx="20.2" cy="16.8" r="2"/><path d="M11 4h2v3h-2zM4.7 14.3l1-1.7 2.5 1.5-1 1.7zM19.3 14.3l-1-1.7-2.5 1.5 1 1.7z"/></svg>"#),
        HostOs::CentOs => Some(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill-rule="evenodd" d="M12 1l3.3 3.3 3-1 .7 3.1 3.1.7-1 3L24 12l-2.9 1.9 1 3-3.1.7-.7 3.1-3-1L12 23l-3.3-3.3-3 1-.7-3.1-3.1-.7 1-3L0 12l2.9-1.9-1-3L5 6.4l.7-3.1 3 1zm0 4.1L9.3 7.8 6.7 6.7l1.1 2.6L5.1 12l2.7 2.7-1.1 2.6 2.6-1.1 2.7 2.7 2.7-2.7 2.6 1.1-1.1-2.6 2.7-2.7-2.7-2.7 1.1-2.6-2.6 1.1z"/><path d="M10.7 8h2.6v2.7H16v2.6h-2.7V16h-2.6v-2.7H8v-2.6h2.7z"/></svg>"#),
        HostOs::Windows => Some(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M2 4.7l9-1.2v8H2zm10.5-1.4L22 2v9.5h-9.5zM2 13h9v8L2 19.8zm10.5 0H22v9.5l-9.5-1.3z"/></svg>"#),
        HostOs::Alpine => Some(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M12 2L1 20h22L12 2zm0 4.4l7.2 11.8h-3.5l-2.1-3-1.6 1.3-1.5-2.2-2.1 3.9H4.8z"/></svg>"#),
        HostOs::Linux => Some(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill-rule="evenodd" d="M12 1.5c-3.4 0-5.3 2.8-5.3 6.2 0 1.5.3 2.5-.8 4.2-1.2 1.9-2.6 4.4-2.1 6.3.3 1 1.2 1.5 2.4 1.5l-.7 1.3c-.4.8.3 1.6 1.2 1.4l3.2-.9c.7.2 1.3.3 2.1.3s1.4-.1 2.1-.3l3.2.9c.9.2 1.6-.6 1.2-1.4l-.7-1.3c1.2 0 2.1-.5 2.4-1.5.5-1.9-.9-4.4-2.1-6.3-1.1-1.7-.8-2.7-.8-4.2 0-3.4-1.9-6.2-5.3-6.2zm-1.7 4a.8.8 0 100 1.6.8.8 0 000-1.6zm3.4 0a.8.8 0 100 1.6.8.8 0 000-1.6zm-1.7 5c-2.5 0-4.4 2.4-4.4 5.2 0 2.2 1.5 3.6 4.4 3.6s4.4-1.4 4.4-3.6c0-2.8-1.9-5.2-4.4-5.2z"/></svg>"#),
        HostOs::MacOs => Some(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M15.2 1.8c.1 2-1.1 3.7-3 3.9-.2-1.8 1.3-3.6 3-3.9zM19.2 8c-2 1.3-2 4.2.2 5.4-.4 1.5-1.1 3-2 4.2-.9 1.3-1.8 2.6-3.1 2.6-1.2 0-1.6-.7-3-.7s-1.9.7-3 .7c-1.3.1-2.3-1.4-3.2-2.7-1.8-2.6-3.1-7.3-1.3-10.4 1-1.7 2.7-2.7 4.5-2.7 1.3 0 2.6.9 3.4.9.8 0 2.2-1 3.8-.9 1 .1 2.8.4 3.7 1.6z"/></svg>"#),
        HostOs::Server => None,
    }
}

#[cfg(test)]
mod tests {
    use pipit_core::HostOs;

    #[test]
    fn identifies_systems_from_ssh_probe_output() {
        for (output, expected) in [
            (
                "Linux\nNAME=\"Debian GNU/Linux\"\nID=debian\n",
                HostOs::Debian,
            ),
            (
                "Linux\nNAME=\"CentOS Linux\"\nID=\"centos\"\n",
                HostOs::CentOs,
            ),
            ("Linux\nID=ubuntu\n", HostOs::Ubuntu),
            ("Linux\nID=alpine\n", HostOs::Alpine),
            ("Linux\nID=rocky\n", HostOs::Linux),
            ("Darwin\n", HostOs::MacOs),
            (
                "\r\nMicrosoft Windows [Version 10.0.26100.1]\r\n",
                HostOs::Windows,
            ),
        ] {
            assert_eq!(HostOs::from_ssh_probe(output), Some(expected));
        }
        assert_eq!(HostOs::from_ssh_probe(""), None);
    }
}

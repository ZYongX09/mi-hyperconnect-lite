use super::*;
use prost::Message as _;
use zbus::Type;

fn go() -> WifiInfo {
    WifiInfo {
        ssid: "DIRECT-test".into(),
        password: "test-only".into(),
        channel: 6,
        kcp_ip: Ipv4Addr::new(192, 168, 49, 1),
        kcp_port: 12345,
        client_ip: None,
        server_mac: "02:00:00:00:00:01".into(),
    }
}

#[test]
fn physical_sync_advertises_gc_without_inventing_5ghz_or_concurrent_radios() {
    assert!(capabilities(0, 2412).is_none());
    for (caps, freq, band) in [
        (0xe8, 2427, false),
        (CAP_RSN, 0, false),
        (CAP_RSN | CAP_5GHZ, 2412, true),
        (CAP_RSN, 5180, true),
    ] {
        let wifi = capabilities(caps, freq).unwrap();
        let proto =
            crate::protocol::wire::lyra::WifiCapabilities::decode(wifi.physical_proto().as_slice())
                .unwrap();
        let flags = proto.flags.unwrap();
        assert!(wifi.supports_gc());
        assert_ne!(flags & WifiCapabilities::SUPPORT_P2P, 0);
        assert_eq!(flags & WifiCapabilities::SUPPORT_BAND_5G != 0, band);
        assert_eq!(
            flags & (WifiCapabilities::SUPPORT_P2P_STATION_COEXIST | WifiCapabilities::SUPPORT_GO),
            0
        );
    }
}

#[test]
fn ephemeral_profile_uses_networkmanager_wire_types_and_no_default_route() {
    let wifi = go();
    let settings = profile("wlan0", &wifi);
    let options = activation_options();
    assert_eq!(Settings::SIGNATURE.to_string(), "a{sa{sv}}");
    assert_eq!(Properties::SIGNATURE.to_string(), "a{sv}");
    assert_eq!(
        settings["802-11-wireless"]["ssid"]
            .value_signature()
            .to_string(),
        "ay"
    );
    assert_eq!(settings["connection"]["autoconnect"], Variant::from(false));
    assert_eq!(
        settings["802-11-wireless"]["assigned-mac-address"],
        Variant::from("preserve")
    );
    assert!(!settings["802-11-wireless"].contains_key("cloned-mac-address"));
    for name in ["never-default", "ignore-auto-dns", "ignore-auto-routes"] {
        assert_eq!(settings["ipv4"][name], Variant::from(true));
    }
    assert_eq!(settings["ipv6"]["method"], Variant::from("disabled"));
    assert_eq!(options["persist"], Variant::from("volatile"));
    assert_eq!(options["bind-activation"], Variant::from("dbus-client"));
    let dev = ObjectPath::from_static_str("/device").unwrap();
    let ap = ObjectPath::from_static_str("/ap").unwrap();
    let msg = zbus::Message::method_call(MANAGER, "AddAndActivateConnection2")
        .build(&(settings, dev, ap, options))
        .unwrap();
    assert_eq!(
        msg.body().signature().to_string().trim_matches(['(', ')']),
        "a{sa{sv}}ooa{sv}"
    );
}

#[test]
fn invalid_desktop_group_stops_before_claiming_the_radio() {
    let mut offer = UpgradeOffer {
        server_id: vec![1],
        medium: upgrade::UpgradeMedium::P2p,
        role_pair: Some(1),
        wifi: go(),
    };
    assert!(cast::check_offer(&offer).is_ok());
    offer.server_id.clear();
    offer.wifi.server_mac.clear();
    assert!(cast::check_offer(&offer).is_ok());
    offer.wifi.server_mac = "not-an-address".into();
    assert_eq!(
        cast::check_offer(&offer),
        Err(Outcome::DirectRejected(
            upgrade::DirectRejection::ServerAddress
        ))
    );
    offer.wifi = go();
    offer.wifi.ssid = "ordinary-network".into();
    assert_eq!(
        cast::check_offer(&offer),
        Err(Outcome::DirectRejected(upgrade::DirectRejection::GroupName))
    );
}

#[test]
fn invalid_offers_are_rejected_before_wifi_activation() {
    assert!(validate_offer(&go()).is_ok());
    for bad in [
        "home",
        "DIRECT-a\n",
        "DIRECT-012345678901234567890123456789",
    ] {
        assert!(
            validate_offer(&WifiInfo {
                ssid: bad.into(),
                ..go()
            })
            .is_err()
        );
    }
    assert!(
        validate_offer(&WifiInfo {
            password: "short".into(),
            ..go()
        })
        .is_err()
    );
    assert!(
        validate_offer(&WifiInfo {
            kcp_ip: Ipv4Addr::LOCALHOST,
            ..go()
        })
        .is_err()
    );
    assert!(
        validate_offer(&WifiInfo {
            kcp_port: 0,
            ..go()
        })
        .is_err()
    );
    assert!(valid_mac("02:12:34:56:78:9a"));
    for mac in [
        "",
        "00:00:00:00:00:00",
        "ff:ff:ff:ff:ff:ff",
        "aa:bb:cc:dd:ee:gg",
    ] {
        assert!(!valid_mac(mac));
    }
}

#[tokio::test]
#[ignore = "requests a real Wi-Fi scan on a connected NetworkManager adapter"]
async fn probe_wifi_refresh_without_changing_connection() -> Result<()> {
    let info = detect_wlan().await.context("no managed Wi-Fi interface")?;
    let bus = system_bus().await?;
    let nm = proxy(&bus, MANAGER, NM).await?;
    let path: OwnedObjectPath = nm
        .call("GetDeviceByIpIface", &(info.interface_name,))
        .await?;
    let dev = proxy(&bus, path.as_str(), DEVICE).await?;
    let wifi = proxy(&bus, path.as_str(), WIRELESS).await?;
    let current: OwnedObjectPath = dev.get_property("ActiveConnection").await?;
    let last: i64 = wifi.get_property("LastScan").await?;
    refresh_wifi(&wifi).await?;
    timeout(Duration::from_secs(8), async {
        while wifi.get_property::<i64>("LastScan").await? == last {
            sleep(POLL).await;
        }
        Ok::<_, zbus::Error>(())
    })
    .await??;
    assert_eq!(
        dev.get_property::<OwnedObjectPath>("ActiveConnection")
            .await?,
        current
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a local NetworkManager-managed, connected Wi-Fi adapter"]
async fn probe_linux_wifi_and_bound_sockets_without_switching_networks() -> Result<()> {
    let info = detect_wlan().await.context("no eligible Wi-Fi interface")?;
    let local = if_addrs::get_if_addrs()?
        .into_iter()
        .find_map(|i| match i.addr {
            if_addrs::IfAddr::V4(v4) if i.name == info.interface_name => Some(v4.ip),
            _ => None,
        })
        .context("no Wi-Fi IPv4 address")?;
    if let Some((source, gateway)) = crate::discovery::find_default_gateway_for_lan(Some(local))?
        && source == local
        && local.is_private()
        && gateway.is_private()
    {
        assert!(lan_profile(local, gateway).await.is_some());
        assert!(lan_profile(local, local).await.is_none());
    }
    let udp = net_bypass::bind_udp_to_local(local).await?;
    let tcp = net_bypass::bind_tcp_to_local(local)?;
    assert!(info.capabilities.supports_gc());
    assert_eq!(
        udp.device()?.as_deref(),
        Some(info.interface_name.as_bytes())
    );
    assert_eq!(
        tcp.device()?.as_deref(),
        Some(info.interface_name.as_bytes())
    );
    println!(
        "Wi-Fi GC enabled, flags={:#010x}; UDP and TCP pinned",
        info.capabilities.flags
    );
    Ok(())
}

#[test]
fn only_accept_on_link_phone_after_dhcp() {
    let local = Ipv4Addr::new(192, 168, 49, 30);
    let mask = Ipv4Addr::new(255, 255, 255, 0);
    assert!(on_link(local, mask, go().kcp_ip));
    for peer in [
        local,
        Ipv4Addr::new(192, 168, 49, 255),
        Ipv4Addr::new(192, 168, 49, 0),
        Ipv4Addr::new(192, 168, 1, 1),
    ] {
        assert!(!on_link(local, mask, peer));
    }
}

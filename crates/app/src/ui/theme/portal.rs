use egui::{Context, Theme};
use futures_lite::{StreamExt, future};
use tokio::sync::watch;
use zbus::{Connection, Proxy, zvariant::OwnedValue};

const NAMESPACE: &str = "org.freedesktop.appearance";
const KEY: &str = "color-scheme";

fn decode(value: &OwnedValue) -> Option<Theme> {
    // Read wraps the value in one more variant than ReadOne and SettingChanged.
    match value.downcast_ref::<u32>().ok()? {
        1 => Some(Theme::Dark),
        2 => Some(Theme::Light),
        _ => None,
    }
}

async fn listen(ctx: &Context, tx: &watch::Sender<Option<Theme>>) -> zbus::Result<()> {
    let conn = Connection::session().await?;
    let settings = Proxy::new(
        &conn,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.Settings",
    )
    .await?;
    let mut changes = settings
        .receive_signal_with_args("SettingChanged", &[(0, NAMESPACE), (1, KEY)])
        .await?;
    let publish = |value: OwnedValue| {
        let next = decode(&value);
        if tx.send_replace(next) != next {
            ctx.request_repaint();
        }
    };
    for method in ["ReadOne", "Read"] {
        if let Ok(value) = settings.call(method, &(NAMESPACE, KEY)).await {
            publish(value);
            break;
        }
    }
    while let Some(message) = changes.next().await {
        if let Ok((namespace, key, value)) =
            message.body().deserialize::<(String, String, OwnedValue)>()
            && namespace == NAMESPACE
            && key == KEY
        {
            publish(value);
        }
    }
    Ok(())
}

pub(super) fn watch(ctx: Context) -> watch::Receiver<Option<Theme>> {
    let (tx, rx) = watch::channel(None);
    // No portal call on the UI thread. Dropping the window or forcing a theme cancels even a pending read.
    let _ = std::thread::Builder::new()
        .name("mi-appearance".into())
        .spawn(move || {
            future::block_on(future::or(tx.closed(), async {
                if let Err(err) = listen(&ctx, &tx).await {
                    tracing::debug!("desktop appearance unavailable: {err}");
                }
            }));
        });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::Value;

    #[test]
    fn understands_both_portal_formats_and_no_preference() {
        for (code, expected) in [
            (1u32, Some(Theme::Dark)),
            (2, Some(Theme::Light)),
            (0, None),
            (3, None),
        ] {
            assert_eq!(decode(&OwnedValue::from(code)), expected);
            let wrapped = Value::Value(Box::new(Value::U32(code)));
            assert_eq!(decode(&OwnedValue::try_from(wrapped).unwrap()), expected);
        }
        assert_eq!(decode(&OwnedValue::from(true)), None);
    }
}

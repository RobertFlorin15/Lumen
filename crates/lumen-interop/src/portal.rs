use std::future::poll_fn;
use std::pin::Pin;
use std::task::Poll;
use std::thread;

use futures_core::Stream;
use lumen_core::{LumenError, PortalAppearance, PortalColorScheme, WatchHandle};
use zbus::{Connection, OwnedVariant, Proxy};

const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const SETTINGS_IFACE: &str = "org.freedesktop.portal.Settings";
const APPEARANCE_NS: &str = "org.freedesktop.appearance";
const COLOR_SCHEME_KEY: &str = "color-scheme";
const ACCENT_COLOR_KEY: &str = "accent-color";

/// Maps the Freedesktop `color-scheme` integer (`0` none, `1` dark, `2` light).
pub fn parse_color_scheme(raw: u32) -> PortalColorScheme {
    match raw {
        1 => PortalColorScheme::PreferDark,
        2 => PortalColorScheme::PreferLight,
        _ => PortalColorScheme::NoPreference,
    }
}

/// Validates and clamps an RGB accent color tuple in `0.0..=1.0`.
pub fn parse_accent_rgb(r: f64, g: f64, b: f64) -> Option<(f32, f32, f32)> {
    if !(0.0..=1.0).contains(&r) || !(0.0..=1.0).contains(&g) || !(0.0..=1.0).contains(&b) {
        return None;
    }
    if !r.is_finite() || !g.is_finite() || !b.is_finite() {
        return None;
    }
    Some((r as f32, g as f32, b as f32))
}

fn value_to_color_scheme(val: &OwnedVariant) -> Option<PortalColorScheme> {
    if let Ok(inner) = val.downcast_ref::<zbus::Variant<'_>>()
        && let Ok(v) = inner.downcast_ref::<u32>()
    {
        return Some(parse_color_scheme(v));
    }
    val.downcast_ref::<u32>().ok().map(parse_color_scheme)
}

fn value_to_accent_rgb(val: &OwnedVariant) -> Option<(f32, f32, f32)> {
    if let Ok(inner) = val.downcast_ref::<zbus::Variant<'_>>()
        && let Ok((r, g, b)) = inner.downcast_ref::<(f64, f64, f64)>()
    {
        return parse_accent_rgb(r, g, b);
    }
    let (r, g, b) = val.downcast_ref::<(f64, f64, f64)>().ok()?;
    parse_accent_rgb(r, g, b)
}

async fn read_one_setting(proxy: &Proxy<'_>, key: &str) -> Option<OwnedVariant> {
    if let Ok(val) = proxy
        .call::<_, _, OwnedVariant>("ReadOne", &(APPEARANCE_NS, key))
        .await
    {
        return Some(val);
    }
    // Fallback for older xdg-desktop-portal versions exposing `Read` (`(ss) -> v`).
    proxy
        .call::<_, _, OwnedVariant>("Read", &(APPEARANCE_NS, key))
        .await
        .ok()
}

async fn query_appearance_async(proxy: &Proxy<'_>) -> PortalAppearance {
    let color_scheme = read_one_setting(proxy, COLOR_SCHEME_KEY)
        .await
        .and_then(|v| value_to_color_scheme(&v))
        .unwrap_or_default();
    let accent_rgb = read_one_setting(proxy, ACCENT_COLOR_KEY)
        .await
        .and_then(|v| value_to_accent_rgb(&v));
    PortalAppearance {
        color_scheme,
        accent_rgb,
    }
}

/// Reads the current GNOME/Freedesktop portal appearance settings once over the session bus.
pub fn read_portal_appearance() -> PortalAppearance {
    zbus::block_on(async {
        let Ok(conn) = Connection::session().await else {
            return PortalAppearance::default();
        };
        let Ok(proxy) = Proxy::new(&conn, PORTAL_DEST, PORTAL_PATH, SETTINGS_IFACE).await else {
            return PortalAppearance::default();
        };
        query_appearance_async(&proxy).await
    })
}

struct PortalGuard {
    stop_tx: flume::Sender<()>,
}

impl Drop for PortalGuard {
    fn drop(&mut self) {
        let _ = self.stop_tx.try_send(());
    }
}

/// Subscribes to live `org.freedesktop.portal.Settings.SettingChanged` events on a dedicated
/// background thread using `zbus 6` without `tokio`.
pub fn subscribe_portal_appearance(
    on_change: Box<dyn Fn(PortalAppearance) + Send + Sync>,
) -> Result<WatchHandle, LumenError> {
    let (stop_tx, stop_rx) = flume::bounded::<()>(1);

    thread::Builder::new()
        .name("lumen-portal".into())
        .spawn(move || {
            zbus::block_on(async move {
                let Ok(conn) = Connection::session().await else {
                    return;
                };
                let Ok(proxy) = Proxy::new(&conn, PORTAL_DEST, PORTAL_PATH, SETTINGS_IFACE).await
                else {
                    return;
                };

                let mut current = query_appearance_async(&proxy).await;
                on_change(current);

                let Ok(mut stream) = proxy.receive_signal("SettingChanged").await else {
                    return;
                };

                let mut stop_fut = Box::pin(stop_rx.recv_async());
                loop {
                    let next_msg = poll_fn(|cx| {
                        if stop_fut.as_mut().poll(cx).is_ready() {
                            return Poll::Ready(None);
                        }
                        match Pin::new(&mut stream).poll_next(cx) {
                            Poll::Ready(Some(msg)) => Poll::Ready(Some(msg)),
                            Poll::Ready(None) => Poll::Ready(None),
                            Poll::Pending => Poll::Pending,
                        }
                    })
                    .await;

                    let Some(msg) = next_msg else {
                        break;
                    };

                    let Ok((ns, key, val)) =
                        msg.body().deserialize::<(String, String, OwnedVariant)>()
                    else {
                        continue;
                    };
                    if ns != APPEARANCE_NS {
                        continue;
                    }
                    let mut changed = false;
                    match key.as_str() {
                        COLOR_SCHEME_KEY => {
                            if let Some(scheme) = value_to_color_scheme(&val)
                                && scheme != current.color_scheme
                            {
                                current.color_scheme = scheme;
                                changed = true;
                            }
                        }
                        ACCENT_COLOR_KEY => {
                            let accent = value_to_accent_rgb(&val);
                            if accent != current.accent_rgb {
                                current.accent_rgb = accent;
                                changed = true;
                            }
                        }
                        _ => {}
                    }
                    if changed {
                        on_change(current);
                    }
                }
            });
        })
        .map_err(|e| LumenError::Interop(format!("failed to spawn portal thread: {e}")))?;

    Ok(WatchHandle::new(PortalGuard { stop_tx }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_color_scheme_variants() {
        assert_eq!(parse_color_scheme(0), PortalColorScheme::NoPreference);
        assert_eq!(parse_color_scheme(1), PortalColorScheme::PreferDark);
        assert_eq!(parse_color_scheme(2), PortalColorScheme::PreferLight);
        assert_eq!(parse_color_scheme(99), PortalColorScheme::NoPreference);
    }

    #[test]
    fn parses_and_validates_accent_rgb() {
        let ok = parse_accent_rgb(0.5, 0.25, 0.75).unwrap();
        assert!((ok.0 - 0.5).abs() < 1e-5);
        assert!(parse_accent_rgb(-0.1, 0.5, 0.5).is_none());
        assert!(parse_accent_rgb(1.2, 0.5, 0.5).is_none());
        assert!(parse_accent_rgb(f64::NAN, 0.5, 0.5).is_none());
    }
}

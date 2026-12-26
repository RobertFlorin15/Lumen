use std::collections::HashMap;
use std::fs::File;
use std::os::fd::AsFd;
use std::path::Path;

use lumen_core::{LumenError, WallpaperOutcome};
use zbus::{Connection, Fd, OwnedObjectPath, Proxy, Variant};

use crate::portal_req::{
    PORTAL_DEST, PORTAL_PATH, REQUEST_IFACE, await_portal_response, next_handle_token,
    request_object_path,
};

const WALLPAPER_IFACE: &str = "org.freedesktop.portal.Wallpaper";

/// Sets the desktop wallpaper via `org.freedesktop.portal.Wallpaper.SetWallpaperFile`.
pub fn set_wallpaper_via_portal(path: &Path) -> Result<WallpaperOutcome, LumenError> {
    let file = File::open(path).map_err(|e| LumenError::io(path, e))?;

    zbus::block_on(async move {
        let conn = Connection::session()
            .await
            .map_err(|e| LumenError::Interop(format!("session D-Bus connect failed: {e}")))?;
        let proxy = Proxy::new(&conn, PORTAL_DEST, PORTAL_PATH, WALLPAPER_IFACE)
            .await
            .map_err(|e| LumenError::Interop(format!("wallpaper portal proxy failed: {e}")))?;

        let token = next_handle_token("lumen_wp");
        let req_path = request_object_path(&conn, &token)?;
        let req_proxy = Proxy::new(&conn, PORTAL_DEST, req_path.as_str(), REQUEST_IFACE)
            .await
            .map_err(|e| LumenError::Interop(format!("request proxy failed: {e}")))?;
        let mut stream = req_proxy
            .receive_signal("Response")
            .await
            .map_err(|e| LumenError::Interop(format!("Response signal subscribe failed: {e}")))?;

        let mut options: HashMap<&str, Variant<'_>> = HashMap::new();
        options.insert("handle_token", Variant::from(token.as_str()));
        options.insert("show-preview", Variant::from(true));
        options.insert("set-on", Variant::from("both"));

        let _: OwnedObjectPath = proxy
            .call("SetWallpaperFile", &("", Fd::from(file.as_fd()), options))
            .await
            .map_err(|e| LumenError::Interop(format!("SetWallpaperFile failed: {e}")))?;

        let (code, _) = await_portal_response(&mut stream, "wallpaper portal").await?;
        match code {
            0 => Ok(WallpaperOutcome::Set),
            1 => Ok(WallpaperOutcome::Cancelled),
            other => Err(LumenError::Interop(format!(
                "wallpaper portal failed with code {other}"
            ))),
        }
    })
}

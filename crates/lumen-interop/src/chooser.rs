use std::collections::HashMap;
use std::path::{Path, PathBuf};

use lumen_core::LumenError;
use zbus::{Connection, OwnedObjectPath, Proxy, Variant};

use crate::portal_req::{
    PORTAL_DEST, PORTAL_PATH, REQUEST_IFACE, await_portal_response, extract_response_uris,
    next_handle_token, parse_file_uri, path_to_nul_bytes, request_object_path,
};

const FILE_CHOOSER_IFACE: &str = "org.freedesktop.portal.FileChooser";

/// Opens the native GNOME/Freedesktop `FileChooser.OpenFile` portal dialog allowing multi-select.
pub fn open_files_via_portal(
    title: &str,
    initial_dir: Option<&Path>,
) -> Result<Vec<PathBuf>, LumenError> {
    zbus::block_on(async move {
        let conn = Connection::session()
            .await
            .map_err(|e| LumenError::Interop(format!("session D-Bus connect failed: {e}")))?;
        let proxy = Proxy::new(&conn, PORTAL_DEST, PORTAL_PATH, FILE_CHOOSER_IFACE)
            .await
            .map_err(|e| LumenError::Interop(format!("file chooser proxy failed: {e}")))?;

        let token = next_handle_token("lumen_open");
        let req_path = request_object_path(&conn, &token)?;
        let req_proxy = Proxy::new(&conn, PORTAL_DEST, req_path.as_str(), REQUEST_IFACE)
            .await
            .map_err(|e| LumenError::Interop(format!("request proxy failed: {e}")))?;
        let mut stream = req_proxy
            .receive_signal("Response")
            .await
            .map_err(|e| LumenError::Interop(format!("Response signal subscribe failed: {e}")))?;

        let filters: Vec<(&str, Vec<(u32, &str)>)> = vec![
            ("Images", vec![(1, "image/*")]),
            ("All Files", vec![(0, "*")]),
        ];
        let folder_bytes = initial_dir.filter(|d| d.is_dir()).map(path_to_nul_bytes);

        let mut options: HashMap<&str, Variant<'_>> = HashMap::new();
        options.insert("handle_token", Variant::from(token.as_str()));
        options.insert("multiple", Variant::from(true));
        options.insert("filters", Variant::from(filters));
        if let Some(ref bytes) = folder_bytes {
            options.insert("current_folder", Variant::from(bytes.as_slice()));
        }

        let _: OwnedObjectPath = proxy
            .call("OpenFile", &("", title, options))
            .await
            .map_err(|e| LumenError::Interop(format!("FileChooser.OpenFile failed: {e}")))?;

        let (code, results) = await_portal_response(&mut stream, "file chooser").await?;
        if code == 1 {
            return Ok(Vec::new());
        }
        if code != 0 {
            return Err(LumenError::Interop(format!(
                "file open dialog failed with code {code}"
            )));
        }

        let paths = extract_response_uris(&results)
            .into_iter()
            .filter_map(|u| parse_file_uri(&u))
            .collect();
        Ok(paths)
    })
}

/// Opens the native GNOME/Freedesktop `FileChooser.SaveFile` portal dialog.
pub fn save_file_via_portal(
    title: &str,
    suggested_name: &str,
    initial_dir: Option<&Path>,
) -> Result<Option<PathBuf>, LumenError> {
    zbus::block_on(async move {
        let conn = Connection::session()
            .await
            .map_err(|e| LumenError::Interop(format!("session D-Bus connect failed: {e}")))?;
        let proxy = Proxy::new(&conn, PORTAL_DEST, PORTAL_PATH, FILE_CHOOSER_IFACE)
            .await
            .map_err(|e| LumenError::Interop(format!("file chooser proxy failed: {e}")))?;

        let token = next_handle_token("lumen_save");
        let req_path = request_object_path(&conn, &token)?;
        let req_proxy = Proxy::new(&conn, PORTAL_DEST, req_path.as_str(), REQUEST_IFACE)
            .await
            .map_err(|e| LumenError::Interop(format!("request proxy failed: {e}")))?;
        let mut stream = req_proxy
            .receive_signal("Response")
            .await
            .map_err(|e| LumenError::Interop(format!("Response signal subscribe failed: {e}")))?;

        let filters: Vec<(&str, Vec<(u32, &str)>)> = vec![
            (
                "Images (PNG, JPEG, WebP)",
                vec![(0, "*.png"), (0, "*.jpg"), (0, "*.jpeg"), (0, "*.webp")],
            ),
            ("PNG Image", vec![(1, "image/png")]),
            ("JPEG Image", vec![(1, "image/jpeg")]),
            ("WebP Image", vec![(1, "image/webp")]),
            ("All Files", vec![(0, "*")]),
        ];
        let folder_bytes = initial_dir.filter(|d| d.is_dir()).map(path_to_nul_bytes);

        let mut options: HashMap<&str, Variant<'_>> = HashMap::new();
        options.insert("handle_token", Variant::from(token.as_str()));
        options.insert("current_name", Variant::from(suggested_name));
        options.insert("filters", Variant::from(filters));
        if let Some(ref bytes) = folder_bytes {
            options.insert("current_folder", Variant::from(bytes.as_slice()));
        }

        let _: OwnedObjectPath = proxy
            .call("SaveFile", &("", title, options))
            .await
            .map_err(|e| LumenError::Interop(format!("FileChooser.SaveFile failed: {e}")))?;

        let (code, results) = await_portal_response(&mut stream, "save dialog").await?;
        if code == 1 {
            return Ok(None);
        }
        if code != 0 {
            return Err(LumenError::Interop(format!(
                "file save dialog failed with code {code}"
            )));
        }

        Ok(extract_response_uris(&results)
            .into_iter()
            .find_map(|u| parse_file_uri(&u)))
    })
}

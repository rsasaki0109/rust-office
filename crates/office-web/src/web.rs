//! WebAssembly entry point: mounts the viewer on `<canvas id="the_canvas_id">`.

use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::{spawn_local, JsFuture};

use crate::{Inbox, IncomingFile, ViewerApp, ACCEPTED_EXTENSIONS};

/// Optional CJK fallback font served next to `index.html`.
const CJK_FONT_URL: &str = "fonts/cjk.ttf";

#[wasm_bindgen(start)]
pub fn start() -> Result<(), JsValue> {
    let window = web_sys::window().ok_or("no window")?;
    let document = window.document().ok_or("no document")?;
    let canvas = document
        .get_element_by_id("the_canvas_id")
        .ok_or("missing #the_canvas_id")?
        .dyn_into::<web_sys::HtmlCanvasElement>()?;

    // `?src=<url>` opens a document fetched from that URL on startup.
    let search = window.location().search().unwrap_or_default();
    let src = web_sys::UrlSearchParams::new_with_str(&search)
        .ok()
        .and_then(|params| params.get("src"))
        .filter(|src| !src.is_empty());

    let inbox = Inbox::default();
    {
        let inbox = inbox.clone();
        spawn_local(async move {
            if let Ok(bytes) = fetch_bytes(CJK_FONT_URL).await {
                inbox.push_font(bytes);
            }
        });
    }
    if let Some(src) = src.clone() {
        let inbox = inbox.clone();
        spawn_local(async move {
            let name = src
                .split(['?', '#'])
                .next()
                .and_then(|path| path.rsplit('/').next())
                .unwrap_or("document")
                .to_string();
            let result = fetch_bytes(&src)
                .await
                .map(|bytes| IncomingFile { name, bytes })
                .map_err(|err| format!("could not fetch {src}: {err}"));
            inbox.push_file(result);
        });
    }

    spawn_local(async move {
        let result = eframe::WebRunner::new()
            .start(
                canvas,
                eframe::WebOptions::default(),
                Box::new(move |cc| {
                    let mut app = ViewerApp::new(cc, inbox).with_picker(pick_file);
                    app.set_loading(src.is_some());
                    Ok(Box::new(app))
                }),
            )
            .await;
        if let Some(loading) = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.get_element_by_id("loading_text"))
        {
            match result {
                Ok(()) => loading.remove(),
                Err(err) => loading.set_inner_html(&format!(
                    "<p>The viewer failed to start: {err:?}</p><p>WebGL is required.</p>"
                )),
            }
        }
    });
    Ok(())
}

async fn fetch_bytes(url: &str) -> Result<Vec<u8>, String> {
    let window = web_sys::window().ok_or("no window")?;
    let response: web_sys::Response = JsFuture::from(window.fetch_with_str(url))
        .await
        .map_err(|e| format!("{e:?}"))?
        .dyn_into()
        .map_err(|e| format!("{e:?}"))?;
    if !response.ok() {
        return Err(format!("HTTP {}", response.status()));
    }
    let buffer = JsFuture::from(response.array_buffer().map_err(|e| format!("{e:?}"))?)
        .await
        .map_err(|e| format!("{e:?}"))?;
    Ok(js_sys::Uint8Array::new(&buffer).to_vec())
}

/// Open the browser's file chooser and deliver the chosen file to the inbox.
fn pick_file(inbox: Inbox) {
    let Some(document) = web_sys::window().and_then(|w| w.document()) else {
        return;
    };
    let Ok(input) = document.create_element("input").and_then(|e| {
        e.dyn_into::<web_sys::HtmlInputElement>()
            .map_err(Into::into)
    }) else {
        return;
    };
    input.set_type("file");
    input.set_accept(ACCEPTED_EXTENSIONS);
    let chosen = input.clone();
    let on_change = Closure::once_into_js(move || {
        let Some(file) = chosen.files().and_then(|files| files.get(0)) else {
            return;
        };
        spawn_local(async move {
            let name = file.name();
            let result = JsFuture::from(file.array_buffer())
                .await
                .map(|buffer| IncomingFile {
                    name: name.clone(),
                    bytes: js_sys::Uint8Array::new(&buffer).to_vec(),
                })
                .map_err(|e| format!("could not read {name}: {e:?}"));
            inbox.push_file(result);
        });
    });
    input.set_onchange(Some(on_change.unchecked_ref()));
    input.click();
}

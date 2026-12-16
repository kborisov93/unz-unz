//! "Choose…" buttons: the system's own folder dialog, next to a field where the
//! folder can still be typed or pasted.

use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::Button;
use gpui_kit::*;

/// A button that opens the folder dialog; `chosen` gets the folder picked (nothing
/// happens if the dialog is cancelled).
pub fn choose_button<V: 'static>(
    id: impl Into<ElementId>,
    cx: &Context<V>,
    chosen: impl Fn(&mut V, PathBuf, &mut Window, &mut Context<V>) + 'static,
) -> Button {
    let chosen = Rc::new(chosen);
    Button::new(id)
        .icon(IconName::FolderOpen)
        .label("Choose…")
        .tooltip("Pick a folder; you can also type or paste it")
        .small()
        .on_click(cx.listener(move |_, _, window, cx| {
            let answer = cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some("Choose".into()),
            });
            let chosen = chosen.clone();
            cx.spawn_in(window, async move |this, cx| {
                match answer.await {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            this.update_in(cx, |view, window, cx| chosen(view, path, window, cx))
                                .ok();
                        }
                    }
                    Ok(Err(e)) => log::warn!("the folder dialog: {e:#}"),
                    _ => {} // cancelled
                }
            })
            .detach();
        }))
}

/// How a chosen folder is written in a field.
pub fn text(path: &std::path::Path) -> String {
    path.to_string_lossy().into_owned()
}

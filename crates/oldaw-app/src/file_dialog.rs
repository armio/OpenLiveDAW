//! The platform's open dialogs, behind one function so the demo engine (which has no disk)
//! can do without them.

use std::path::PathBuf;

use gpui::{App, PathPromptOptions, Task};

/// What the user is asked to pick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    /// An existing session file (`*.oldaw`).
    SessionFile,
    /// The folder a new session folder is created in.
    Folder,
}

/// The path the stub answers with in demo mode.
pub fn demo_path(pick: Pick) -> PathBuf {
    match pick {
        Pick::SessionFile => PathBuf::from("/Volumes/Recordings/Club Night/Club Night.oldaw"),
        Pick::Folder => PathBuf::from("/Volumes/Recordings"),
    }
}

/// Ask for a path. Resolves to `None` when the user cancels or the platform has no dialog.
/// In demo mode nothing is shown and [`demo_path`] is returned.
pub fn pick(pick: Pick, demo: bool, cx: &mut App) -> Task<Option<PathBuf>> {
    if demo {
        return Task::ready(Some(demo_path(pick)));
    }
    let receiver = cx.prompt_for_paths(PathPromptOptions {
        files: pick == Pick::SessionFile,
        directories: pick == Pick::Folder,
        multiple: false,
        prompt: Some(match pick {
            Pick::SessionFile => "Open session".into(),
            Pick::Folder => "Choose folder".into(),
        }),
    });
    // Awaited on the main thread: the answer comes from the platform's dialog callback
    // there, and the caller continues there as well.
    cx.spawn(async move |_| match receiver.await {
        Ok(Ok(paths)) => paths.and_then(|mut paths| paths.pop()),
        Ok(Err(err)) => {
            log::error!("file dialog failed: {err:#}");
            None
        }
        Err(_) => None,
    })
}

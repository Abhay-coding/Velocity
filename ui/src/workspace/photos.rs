use std::path::Path;

use windows::{
    core::{RuntimeType, HSTRING},
    Foundation::{AsyncOperationCompletedHandler, IAsyncOperation},
    Storage::{Search::CommonFileQuery, StorageFile, StorageFolder},
    System::{Launcher, LauncherOptions},
};

async fn completed<T: RuntimeType + 'static>(
    operation: IAsyncOperation<T>,
) -> windows::core::Result<T> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let mut sender = Some(sender);
    operation.SetCompleted(&AsyncOperationCompletedHandler::new(move |_, _| {
        if let Some(sender) = sender.take() {
            let _ = sender.send(());
        }
        Ok(())
    }))?;
    let _ = receiver.await;
    operation.GetResults()
}

pub(crate) async fn open_with_neighbors(path: &Path) -> windows::core::Result<bool> {
    let Some(parent) = path.parent() else {
        return Ok(false);
    };
    let folder = completed(StorageFolder::GetFolderFromPathAsync(&HSTRING::from(
        parent.as_os_str(),
    ))?)
    .await?;
    let file = completed(StorageFile::GetFileFromPathAsync(&HSTRING::from(
        path.as_os_str(),
    ))?)
    .await?;
    let options = LauncherOptions::new()?;
    let neighbors = folder.CreateFileQuery(CommonFileQuery::DefaultQuery)?;
    options.SetNeighboringFilesQuery(&neighbors)?;
    completed(Launcher::LaunchFileWithOptionsAsync(&file, &options)?).await
}

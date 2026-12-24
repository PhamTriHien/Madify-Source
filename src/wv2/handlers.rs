use super::com::*;
use super::string_from_pcwstr;
use std::cell::{Cell, RefCell};
use windows::Win32::System::Com::IStream;
use windows_core::{implement, BOOL, HRESULT, IUnknown, PCWSTR, Ref, Result};

#[implement(ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler)]
pub struct CreateCoreWebView2EnvironmentCompletedHandler(
    Cell<Option<Box<dyn FnOnce(Result<()>, Option<ICoreWebView2Environment>) -> Result<()>>>>,
);
impl CreateCoreWebView2EnvironmentCompletedHandler {
    pub fn create(
        cb: Box<dyn FnOnce(Result<()>, Option<ICoreWebView2Environment>) -> Result<()>>,
    ) -> ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler {
        Self(Cell::new(Some(cb))).into()
    }
}
impl ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler_Impl
    for CreateCoreWebView2EnvironmentCompletedHandler_Impl
{
    fn Invoke(&self, hr: HRESULT, arg: Ref<'_, ICoreWebView2Environment>) -> Result<()> {
        match self.0.take() {
            Some(cb) => cb(hr.ok(), arg.cloned()),
            None => Ok(()),
        }
    }
}

#[implement(ICoreWebView2CreateCoreWebView2ControllerCompletedHandler)]
pub struct CreateCoreWebView2ControllerCompletedHandler(
    Cell<Option<Box<dyn FnOnce(Result<()>, Option<ICoreWebView2Controller>) -> Result<()>>>>,
);
impl CreateCoreWebView2ControllerCompletedHandler {
    pub fn create(
        cb: Box<dyn FnOnce(Result<()>, Option<ICoreWebView2Controller>) -> Result<()>>,
    ) -> ICoreWebView2CreateCoreWebView2ControllerCompletedHandler {
        Self(Cell::new(Some(cb))).into()
    }
}
impl ICoreWebView2CreateCoreWebView2ControllerCompletedHandler_Impl
    for CreateCoreWebView2ControllerCompletedHandler_Impl
{
    fn Invoke(&self, hr: HRESULT, arg: Ref<'_, ICoreWebView2Controller>) -> Result<()> {
        match self.0.take() {
            Some(cb) => cb(hr.ok(), arg.cloned()),
            None => Ok(()),
        }
    }
}

#[implement(ICoreWebView2AddScriptToExecuteOnDocumentCreatedCompletedHandler)]
pub struct AddScriptToExecuteOnDocumentCreatedCompletedHandler(
    Cell<Option<Box<dyn FnOnce(Result<()>, String) -> Result<()>>>>,
);
impl AddScriptToExecuteOnDocumentCreatedCompletedHandler {
    pub fn create(
        cb: Box<dyn FnOnce(Result<()>, String) -> Result<()>>,
    ) -> ICoreWebView2AddScriptToExecuteOnDocumentCreatedCompletedHandler {
        Self(Cell::new(Some(cb))).into()
    }
}
impl ICoreWebView2AddScriptToExecuteOnDocumentCreatedCompletedHandler_Impl
    for AddScriptToExecuteOnDocumentCreatedCompletedHandler_Impl
{
    fn Invoke(&self, hr: HRESULT, arg: PCWSTR) -> Result<()> {
        match self.0.take() {
            Some(cb) => cb(hr.ok(), string_from_pcwstr(&arg)),
            None => Ok(()),
        }
    }
}

#[implement(ICoreWebView2ExecuteScriptCompletedHandler)]
pub struct ExecuteScriptCompletedHandler(
    Cell<Option<Box<dyn FnOnce(Result<()>, String) -> Result<()>>>>,
);
impl ExecuteScriptCompletedHandler {
    pub fn create(
        cb: Box<dyn FnOnce(Result<()>, String) -> Result<()>>,
    ) -> ICoreWebView2ExecuteScriptCompletedHandler {
        Self(Cell::new(Some(cb))).into()
    }
}
impl ICoreWebView2ExecuteScriptCompletedHandler_Impl for ExecuteScriptCompletedHandler_Impl {
    fn Invoke(&self, hr: HRESULT, arg: PCWSTR) -> Result<()> {
        match self.0.take() {
            Some(cb) => cb(hr.ok(), string_from_pcwstr(&arg)),
            None => Ok(()),
        }
    }
}

#[implement(ICoreWebView2CallDevToolsProtocolMethodCompletedHandler)]
pub struct CallDevToolsProtocolMethodCompletedHandler(
    Cell<Option<Box<dyn FnOnce(Result<()>, String) -> Result<()>>>>,
);
impl CallDevToolsProtocolMethodCompletedHandler {
    pub fn create(
        cb: Box<dyn FnOnce(Result<()>, String) -> Result<()>>,
    ) -> ICoreWebView2CallDevToolsProtocolMethodCompletedHandler {
        Self(Cell::new(Some(cb))).into()
    }
}
impl ICoreWebView2CallDevToolsProtocolMethodCompletedHandler_Impl
    for CallDevToolsProtocolMethodCompletedHandler_Impl
{
    fn Invoke(&self, hr: HRESULT, arg: PCWSTR) -> Result<()> {
        match self.0.take() {
            Some(cb) => cb(hr.ok(), string_from_pcwstr(&arg)),
            None => Ok(()),
        }
    }
}

#[implement(ICoreWebView2GetCookiesCompletedHandler)]
pub struct GetCookiesCompletedHandler(
    Cell<Option<Box<dyn FnOnce(Result<()>, Option<ICoreWebView2CookieList>) -> Result<()>>>>,
);
impl GetCookiesCompletedHandler {
    pub fn create(
        cb: Box<dyn FnOnce(Result<()>, Option<ICoreWebView2CookieList>) -> Result<()>>,
    ) -> ICoreWebView2GetCookiesCompletedHandler {
        Self(Cell::new(Some(cb))).into()
    }
}
impl ICoreWebView2GetCookiesCompletedHandler_Impl for GetCookiesCompletedHandler_Impl {
    fn Invoke(&self, hr: HRESULT, arg: Ref<'_, ICoreWebView2CookieList>) -> Result<()> {
        match self.0.take() {
            Some(cb) => cb(hr.ok(), arg.cloned()),
            None => Ok(()),
        }
    }
}

#[implement(ICoreWebView2GetFaviconCompletedHandler)]
pub struct GetFaviconCompletedHandler(
    Cell<Option<Box<dyn FnOnce(Result<()>, Option<IStream>) -> Result<()>>>>,
);
impl GetFaviconCompletedHandler {
    pub fn create(
        cb: Box<dyn FnOnce(Result<()>, Option<IStream>) -> Result<()>>,
    ) -> ICoreWebView2GetFaviconCompletedHandler {
        Self(Cell::new(Some(cb))).into()
    }
}
impl ICoreWebView2GetFaviconCompletedHandler_Impl for GetFaviconCompletedHandler_Impl {
    fn Invoke(&self, hr: HRESULT, arg: Ref<'_, IStream>) -> Result<()> {
        match self.0.take() {
            Some(cb) => cb(hr.ok(), arg.cloned()),
            None => Ok(()),
        }
    }
}

#[implement(ICoreWebView2TrySuspendCompletedHandler)]
pub struct TrySuspendCompletedHandler(
    Cell<Option<Box<dyn FnOnce(Result<()>, bool) -> Result<()>>>>,
);
impl TrySuspendCompletedHandler {
    pub fn create(
        cb: Box<dyn FnOnce(Result<()>, bool) -> Result<()>>,
    ) -> ICoreWebView2TrySuspendCompletedHandler {
        Self(Cell::new(Some(cb))).into()
    }
}
impl ICoreWebView2TrySuspendCompletedHandler_Impl for TrySuspendCompletedHandler_Impl {
    fn Invoke(&self, hr: HRESULT, arg: BOOL) -> Result<()> {
        match self.0.take() {
            Some(cb) => cb(hr.ok(), arg.as_bool()),
            None => Ok(()),
        }
    }
}

#[implement(ICoreWebView2ClearBrowsingDataCompletedHandler)]
pub struct ClearBrowsingDataCompletedHandler(
    Cell<Option<Box<dyn FnOnce(Result<()>) -> Result<()>>>>,
);
impl ClearBrowsingDataCompletedHandler {
    pub fn create(
        cb: Box<dyn FnOnce(Result<()>) -> Result<()>>,
    ) -> ICoreWebView2ClearBrowsingDataCompletedHandler {
        Self(Cell::new(Some(cb))).into()
    }
}
impl ICoreWebView2ClearBrowsingDataCompletedHandler_Impl
    for ClearBrowsingDataCompletedHandler_Impl
{
    fn Invoke(&self, hr: HRESULT) -> Result<()> {
        match self.0.take() {
            Some(cb) => cb(hr.ok()),
            None => Ok(()),
        }
    }
}

#[implement(ICoreWebView2ProfileGetBrowserExtensionsCompletedHandler)]
pub struct ProfileGetBrowserExtensionsCompletedHandler(
    Cell<
        Option<
            Box<dyn FnOnce(Result<()>, Option<ICoreWebView2BrowserExtensionList>) -> Result<()>>,
        >,
    >,
);
impl ProfileGetBrowserExtensionsCompletedHandler {
    pub fn create(
        cb: Box<dyn FnOnce(Result<()>, Option<ICoreWebView2BrowserExtensionList>) -> Result<()>>,
    ) -> ICoreWebView2ProfileGetBrowserExtensionsCompletedHandler {
        Self(Cell::new(Some(cb))).into()
    }
}
impl ICoreWebView2ProfileGetBrowserExtensionsCompletedHandler_Impl
    for ProfileGetBrowserExtensionsCompletedHandler_Impl
{
    fn Invoke(
        &self,
        hr: HRESULT,
        arg: Ref<'_, ICoreWebView2BrowserExtensionList>,
    ) -> Result<()> {
        match self.0.take() {
            Some(cb) => cb(hr.ok(), arg.cloned()),
            None => Ok(()),
        }
    }
}

#[implement(ICoreWebView2ProfileAddBrowserExtensionCompletedHandler)]
pub struct ProfileAddBrowserExtensionCompletedHandler(
    Cell<
        Option<Box<dyn FnOnce(Result<()>, Option<ICoreWebView2BrowserExtension>) -> Result<()>>>,
    >,
);
impl ProfileAddBrowserExtensionCompletedHandler {
    pub fn create(
        cb: Box<dyn FnOnce(Result<()>, Option<ICoreWebView2BrowserExtension>) -> Result<()>>,
    ) -> ICoreWebView2ProfileAddBrowserExtensionCompletedHandler {
        Self(Cell::new(Some(cb))).into()
    }
}
impl ICoreWebView2ProfileAddBrowserExtensionCompletedHandler_Impl
    for ProfileAddBrowserExtensionCompletedHandler_Impl
{
    fn Invoke(&self, hr: HRESULT, arg: Ref<'_, ICoreWebView2BrowserExtension>) -> Result<()> {
        match self.0.take() {
            Some(cb) => cb(hr.ok(), arg.cloned()),
            None => Ok(()),
        }
    }
}

#[implement(ICoreWebView2BrowserExtensionRemoveCompletedHandler)]
pub struct BrowserExtensionRemoveCompletedHandler(
    Cell<Option<Box<dyn FnOnce(Result<()>) -> Result<()>>>>,
);
impl BrowserExtensionRemoveCompletedHandler {
    pub fn create(
        cb: Box<dyn FnOnce(Result<()>) -> Result<()>>,
    ) -> ICoreWebView2BrowserExtensionRemoveCompletedHandler {
        Self(Cell::new(Some(cb))).into()
    }
}
impl ICoreWebView2BrowserExtensionRemoveCompletedHandler_Impl
    for BrowserExtensionRemoveCompletedHandler_Impl
{
    fn Invoke(&self, hr: HRESULT) -> Result<()> {
        match self.0.take() {
            Some(cb) => cb(hr.ok()),
            None => Ok(()),
        }
    }
}

#[implement(ICoreWebView2BrowserExtensionEnableCompletedHandler)]
pub struct BrowserExtensionEnableCompletedHandler(
    Cell<Option<Box<dyn FnOnce(Result<()>) -> Result<()>>>>,
);
impl BrowserExtensionEnableCompletedHandler {
    pub fn create(
        cb: Box<dyn FnOnce(Result<()>) -> Result<()>>,
    ) -> ICoreWebView2BrowserExtensionEnableCompletedHandler {
        Self(Cell::new(Some(cb))).into()
    }
}
impl ICoreWebView2BrowserExtensionEnableCompletedHandler_Impl
    for BrowserExtensionEnableCompletedHandler_Impl
{
    fn Invoke(&self, hr: HRESULT) -> Result<()> {
        match self.0.take() {
            Some(cb) => cb(hr.ok()),
            None => Ok(()),
        }
    }
}

#[implement(ICoreWebView2DocumentTitleChangedEventHandler)]
pub struct DocumentTitleChangedEventHandler(
    RefCell<Box<dyn FnMut(Option<ICoreWebView2>, Option<IUnknown>) -> Result<()>>>,
);
impl DocumentTitleChangedEventHandler {
    pub fn create(
        cb: Box<dyn FnMut(Option<ICoreWebView2>, Option<IUnknown>) -> Result<()>>,
    ) -> ICoreWebView2DocumentTitleChangedEventHandler {
        Self(RefCell::new(cb)).into()
    }
}
impl ICoreWebView2DocumentTitleChangedEventHandler_Impl for DocumentTitleChangedEventHandler_Impl {
    fn Invoke(&self, sender: Ref<'_, ICoreWebView2>, args: Ref<'_, IUnknown>) -> Result<()> {
        (self.0.borrow_mut())(sender.cloned(), args.cloned())
    }
}

#[implement(ICoreWebView2SourceChangedEventHandler)]
pub struct SourceChangedEventHandler(
    RefCell<
        Box<
            dyn FnMut(Option<ICoreWebView2>, Option<ICoreWebView2SourceChangedEventArgs>)
                -> Result<()>,
        >,
    >,
);
impl SourceChangedEventHandler {
    pub fn create(
        cb: Box<
            dyn FnMut(Option<ICoreWebView2>, Option<ICoreWebView2SourceChangedEventArgs>)
                -> Result<()>,
        >,
    ) -> ICoreWebView2SourceChangedEventHandler {
        Self(RefCell::new(cb)).into()
    }
}
impl ICoreWebView2SourceChangedEventHandler_Impl for SourceChangedEventHandler_Impl {
    fn Invoke(
        &self,
        sender: Ref<'_, ICoreWebView2>,
        args: Ref<'_, ICoreWebView2SourceChangedEventArgs>,
    ) -> Result<()> {
        (self.0.borrow_mut())(sender.cloned(), args.cloned())
    }
}

#[implement(ICoreWebView2NavigationStartingEventHandler)]
pub struct NavigationStartingEventHandler(
    RefCell<
        Box<
            dyn FnMut(Option<ICoreWebView2>, Option<ICoreWebView2NavigationStartingEventArgs>)
                -> Result<()>,
        >,
    >,
);
impl NavigationStartingEventHandler {
    pub fn create(
        cb: Box<
            dyn FnMut(Option<ICoreWebView2>, Option<ICoreWebView2NavigationStartingEventArgs>)
                -> Result<()>,
        >,
    ) -> ICoreWebView2NavigationStartingEventHandler {
        Self(RefCell::new(cb)).into()
    }
}
impl ICoreWebView2NavigationStartingEventHandler_Impl for NavigationStartingEventHandler_Impl {
    fn Invoke(
        &self,
        sender: Ref<'_, ICoreWebView2>,
        args: Ref<'_, ICoreWebView2NavigationStartingEventArgs>,
    ) -> Result<()> {
        (self.0.borrow_mut())(sender.cloned(), args.cloned())
    }
}

#[implement(ICoreWebView2NavigationCompletedEventHandler)]
pub struct NavigationCompletedEventHandler(
    RefCell<
        Box<
            dyn FnMut(Option<ICoreWebView2>, Option<ICoreWebView2NavigationCompletedEventArgs>)
                -> Result<()>,
        >,
    >,
);
impl NavigationCompletedEventHandler {
    pub fn create(
        cb: Box<
            dyn FnMut(Option<ICoreWebView2>, Option<ICoreWebView2NavigationCompletedEventArgs>)
                -> Result<()>,
        >,
    ) -> ICoreWebView2NavigationCompletedEventHandler {
        Self(RefCell::new(cb)).into()
    }
}
impl ICoreWebView2NavigationCompletedEventHandler_Impl for NavigationCompletedEventHandler_Impl {
    fn Invoke(
        &self,
        sender: Ref<'_, ICoreWebView2>,
        args: Ref<'_, ICoreWebView2NavigationCompletedEventArgs>,
    ) -> Result<()> {
        (self.0.borrow_mut())(sender.cloned(), args.cloned())
    }
}

#[implement(ICoreWebView2HistoryChangedEventHandler)]
pub struct HistoryChangedEventHandler(
    RefCell<Box<dyn FnMut(Option<ICoreWebView2>, Option<IUnknown>) -> Result<()>>>,
);
impl HistoryChangedEventHandler {
    pub fn create(
        cb: Box<dyn FnMut(Option<ICoreWebView2>, Option<IUnknown>) -> Result<()>>,
    ) -> ICoreWebView2HistoryChangedEventHandler {
        Self(RefCell::new(cb)).into()
    }
}
impl ICoreWebView2HistoryChangedEventHandler_Impl for HistoryChangedEventHandler_Impl {
    fn Invoke(&self, sender: Ref<'_, ICoreWebView2>, args: Ref<'_, IUnknown>) -> Result<()> {
        (self.0.borrow_mut())(sender.cloned(), args.cloned())
    }
}

#[implement(ICoreWebView2WindowCloseRequestedEventHandler)]
pub struct WindowCloseRequestedEventHandler(
    RefCell<Box<dyn FnMut(Option<ICoreWebView2>, Option<IUnknown>) -> Result<()>>>,
);
impl WindowCloseRequestedEventHandler {
    pub fn create(
        cb: Box<dyn FnMut(Option<ICoreWebView2>, Option<IUnknown>) -> Result<()>>,
    ) -> ICoreWebView2WindowCloseRequestedEventHandler {
        Self(RefCell::new(cb)).into()
    }
}
impl ICoreWebView2WindowCloseRequestedEventHandler_Impl for WindowCloseRequestedEventHandler_Impl {
    fn Invoke(&self, sender: Ref<'_, ICoreWebView2>, args: Ref<'_, IUnknown>) -> Result<()> {
        (self.0.borrow_mut())(sender.cloned(), args.cloned())
    }
}

#[implement(ICoreWebView2ContainsFullScreenElementChangedEventHandler)]
pub struct ContainsFullScreenElementChangedEventHandler(
    RefCell<Box<dyn FnMut(Option<ICoreWebView2>, Option<IUnknown>) -> Result<()>>>,
);
impl ContainsFullScreenElementChangedEventHandler {
    pub fn create(
        cb: Box<dyn FnMut(Option<ICoreWebView2>, Option<IUnknown>) -> Result<()>>,
    ) -> ICoreWebView2ContainsFullScreenElementChangedEventHandler {
        Self(RefCell::new(cb)).into()
    }
}
impl ICoreWebView2ContainsFullScreenElementChangedEventHandler_Impl
    for ContainsFullScreenElementChangedEventHandler_Impl
{
    fn Invoke(&self, sender: Ref<'_, ICoreWebView2>, args: Ref<'_, IUnknown>) -> Result<()> {
        (self.0.borrow_mut())(sender.cloned(), args.cloned())
    }
}

#[implement(ICoreWebView2NewWindowRequestedEventHandler)]
pub struct NewWindowRequestedEventHandler(
    RefCell<
        Box<
            dyn FnMut(Option<ICoreWebView2>, Option<ICoreWebView2NewWindowRequestedEventArgs>)
                -> Result<()>,
        >,
    >,
);
impl NewWindowRequestedEventHandler {
    pub fn create(
        cb: Box<
            dyn FnMut(Option<ICoreWebView2>, Option<ICoreWebView2NewWindowRequestedEventArgs>)
                -> Result<()>,
        >,
    ) -> ICoreWebView2NewWindowRequestedEventHandler {
        Self(RefCell::new(cb)).into()
    }
}
impl ICoreWebView2NewWindowRequestedEventHandler_Impl for NewWindowRequestedEventHandler_Impl {
    fn Invoke(
        &self,
        sender: Ref<'_, ICoreWebView2>,
        args: Ref<'_, ICoreWebView2NewWindowRequestedEventArgs>,
    ) -> Result<()> {
        (self.0.borrow_mut())(sender.cloned(), args.cloned())
    }
}

#[implement(ICoreWebView2ProcessFailedEventHandler)]
pub struct ProcessFailedEventHandler(
    RefCell<
        Box<
            dyn FnMut(Option<ICoreWebView2>, Option<ICoreWebView2ProcessFailedEventArgs>)
                -> Result<()>,
        >,
    >,
);
impl ProcessFailedEventHandler {
    pub fn create(
        cb: Box<
            dyn FnMut(Option<ICoreWebView2>, Option<ICoreWebView2ProcessFailedEventArgs>)
                -> Result<()>,
        >,
    ) -> ICoreWebView2ProcessFailedEventHandler {
        Self(RefCell::new(cb)).into()
    }
}
impl ICoreWebView2ProcessFailedEventHandler_Impl for ProcessFailedEventHandler_Impl {
    fn Invoke(
        &self,
        sender: Ref<'_, ICoreWebView2>,
        args: Ref<'_, ICoreWebView2ProcessFailedEventArgs>,
    ) -> Result<()> {
        (self.0.borrow_mut())(sender.cloned(), args.cloned())
    }
}

#[implement(ICoreWebView2DOMContentLoadedEventHandler)]
pub struct DOMContentLoadedEventHandler(
    RefCell<
        Box<
            dyn FnMut(Option<ICoreWebView2>, Option<ICoreWebView2DOMContentLoadedEventArgs>)
                -> Result<()>,
        >,
    >,
);
impl DOMContentLoadedEventHandler {
    pub fn create(
        cb: Box<
            dyn FnMut(Option<ICoreWebView2>, Option<ICoreWebView2DOMContentLoadedEventArgs>)
                -> Result<()>,
        >,
    ) -> ICoreWebView2DOMContentLoadedEventHandler {
        Self(RefCell::new(cb)).into()
    }
}
impl ICoreWebView2DOMContentLoadedEventHandler_Impl for DOMContentLoadedEventHandler_Impl {
    fn Invoke(
        &self,
        sender: Ref<'_, ICoreWebView2>,
        args: Ref<'_, ICoreWebView2DOMContentLoadedEventArgs>,
    ) -> Result<()> {
        (self.0.borrow_mut())(sender.cloned(), args.cloned())
    }
}

#[implement(ICoreWebView2WebResourceResponseReceivedEventHandler)]
pub struct WebResourceResponseReceivedEventHandler(
    RefCell<
        Box<
            dyn FnMut(
                Option<ICoreWebView2>,
                Option<ICoreWebView2WebResourceResponseReceivedEventArgs>,
            ) -> Result<()>,
        >,
    >,
);
impl WebResourceResponseReceivedEventHandler {
    pub fn create(
        cb: Box<
            dyn FnMut(
                Option<ICoreWebView2>,
                Option<ICoreWebView2WebResourceResponseReceivedEventArgs>,
            ) -> Result<()>,
        >,
    ) -> ICoreWebView2WebResourceResponseReceivedEventHandler {
        Self(RefCell::new(cb)).into()
    }
}
impl ICoreWebView2WebResourceResponseReceivedEventHandler_Impl
    for WebResourceResponseReceivedEventHandler_Impl
{
    fn Invoke(
        &self,
        sender: Ref<'_, ICoreWebView2>,
        args: Ref<'_, ICoreWebView2WebResourceResponseReceivedEventArgs>,
    ) -> Result<()> {
        (self.0.borrow_mut())(sender.cloned(), args.cloned())
    }
}

#[implement(ICoreWebView2DownloadStartingEventHandler)]
pub struct DownloadStartingEventHandler(
    RefCell<
        Box<
            dyn FnMut(Option<ICoreWebView2>, Option<ICoreWebView2DownloadStartingEventArgs>)
                -> Result<()>,
        >,
    >,
);
impl DownloadStartingEventHandler {
    pub fn create(
        cb: Box<
            dyn FnMut(Option<ICoreWebView2>, Option<ICoreWebView2DownloadStartingEventArgs>)
                -> Result<()>,
        >,
    ) -> ICoreWebView2DownloadStartingEventHandler {
        Self(RefCell::new(cb)).into()
    }
}
impl ICoreWebView2DownloadStartingEventHandler_Impl for DownloadStartingEventHandler_Impl {
    fn Invoke(
        &self,
        sender: Ref<'_, ICoreWebView2>,
        args: Ref<'_, ICoreWebView2DownloadStartingEventArgs>,
    ) -> Result<()> {
        (self.0.borrow_mut())(sender.cloned(), args.cloned())
    }
}

#[implement(ICoreWebView2StateChangedEventHandler)]
pub struct StateChangedEventHandler(
    RefCell<Box<dyn FnMut(Option<ICoreWebView2DownloadOperation>, Option<IUnknown>) -> Result<()>>>,
);
impl StateChangedEventHandler {
    pub fn create(
        cb: Box<dyn FnMut(Option<ICoreWebView2DownloadOperation>, Option<IUnknown>) -> Result<()>>,
    ) -> ICoreWebView2StateChangedEventHandler {
        Self(RefCell::new(cb)).into()
    }
}
impl ICoreWebView2StateChangedEventHandler_Impl for StateChangedEventHandler_Impl {
    fn Invoke(
        &self,
        sender: Ref<'_, ICoreWebView2DownloadOperation>,
        args: Ref<'_, IUnknown>,
    ) -> Result<()> {
        (self.0.borrow_mut())(sender.cloned(), args.cloned())
    }
}

#[implement(ICoreWebView2IsDocumentPlayingAudioChangedEventHandler)]
pub struct IsDocumentPlayingAudioChangedEventHandler(
    RefCell<Box<dyn FnMut(Option<ICoreWebView2>, Option<IUnknown>) -> Result<()>>>,
);
impl IsDocumentPlayingAudioChangedEventHandler {
    pub fn create(
        cb: Box<dyn FnMut(Option<ICoreWebView2>, Option<IUnknown>) -> Result<()>>,
    ) -> ICoreWebView2IsDocumentPlayingAudioChangedEventHandler {
        Self(RefCell::new(cb)).into()
    }
}
impl ICoreWebView2IsDocumentPlayingAudioChangedEventHandler_Impl
    for IsDocumentPlayingAudioChangedEventHandler_Impl
{
    fn Invoke(&self, sender: Ref<'_, ICoreWebView2>, args: Ref<'_, IUnknown>) -> Result<()> {
        (self.0.borrow_mut())(sender.cloned(), args.cloned())
    }
}

#[implement(ICoreWebView2FaviconChangedEventHandler)]
pub struct FaviconChangedEventHandler(
    RefCell<Box<dyn FnMut(Option<ICoreWebView2>, Option<IUnknown>) -> Result<()>>>,
);
impl FaviconChangedEventHandler {
    pub fn create(
        cb: Box<dyn FnMut(Option<ICoreWebView2>, Option<IUnknown>) -> Result<()>>,
    ) -> ICoreWebView2FaviconChangedEventHandler {
        Self(RefCell::new(cb)).into()
    }
}
impl ICoreWebView2FaviconChangedEventHandler_Impl for FaviconChangedEventHandler_Impl {
    fn Invoke(&self, sender: Ref<'_, ICoreWebView2>, args: Ref<'_, IUnknown>) -> Result<()> {
        (self.0.borrow_mut())(sender.cloned(), args.cloned())
    }
}

#[implement(ICoreWebView2WebResourceRequestedEventHandler)]
pub struct WebResourceRequestedEventHandler(
    RefCell<
        Box<
            dyn FnMut(Option<ICoreWebView2>, Option<ICoreWebView2WebResourceRequestedEventArgs>)
                -> Result<()>,
        >,
    >,
);
impl WebResourceRequestedEventHandler {
    pub fn create(
        cb: Box<
            dyn FnMut(Option<ICoreWebView2>, Option<ICoreWebView2WebResourceRequestedEventArgs>)
                -> Result<()>,
        >,
    ) -> ICoreWebView2WebResourceRequestedEventHandler {
        Self(RefCell::new(cb)).into()
    }
}
impl ICoreWebView2WebResourceRequestedEventHandler_Impl for WebResourceRequestedEventHandler_Impl {
    fn Invoke(
        &self,
        sender: Ref<'_, ICoreWebView2>,
        args: Ref<'_, ICoreWebView2WebResourceRequestedEventArgs>,
    ) -> Result<()> {
        (self.0.borrow_mut())(sender.cloned(), args.cloned())
    }
}

#[implement(ICoreWebView2WebMessageReceivedEventHandler)]
pub struct WebMessageReceivedEventHandler(
    RefCell<
        Box<
            dyn FnMut(Option<ICoreWebView2>, Option<ICoreWebView2WebMessageReceivedEventArgs>)
                -> Result<()>,
        >,
    >,
);
impl WebMessageReceivedEventHandler {
    pub fn create(
        cb: Box<
            dyn FnMut(Option<ICoreWebView2>, Option<ICoreWebView2WebMessageReceivedEventArgs>)
                -> Result<()>,
        >,
    ) -> ICoreWebView2WebMessageReceivedEventHandler {
        Self(RefCell::new(cb)).into()
    }
}
impl ICoreWebView2WebMessageReceivedEventHandler_Impl for WebMessageReceivedEventHandler_Impl {
    fn Invoke(
        &self,
        sender: Ref<'_, ICoreWebView2>,
        args: Ref<'_, ICoreWebView2WebMessageReceivedEventArgs>,
    ) -> Result<()> {
        (self.0.borrow_mut())(sender.cloned(), args.cloned())
    }
}

#[implement(ICoreWebView2AcceleratorKeyPressedEventHandler)]
pub struct AcceleratorKeyPressedEventHandler(
    RefCell<
        Box<
            dyn FnMut(
                Option<ICoreWebView2Controller>,
                Option<ICoreWebView2AcceleratorKeyPressedEventArgs>,
            ) -> Result<()>,
        >,
    >,
);
impl AcceleratorKeyPressedEventHandler {
    pub fn create(
        cb: Box<
            dyn FnMut(
                Option<ICoreWebView2Controller>,
                Option<ICoreWebView2AcceleratorKeyPressedEventArgs>,
            ) -> Result<()>,
        >,
    ) -> ICoreWebView2AcceleratorKeyPressedEventHandler {
        Self(RefCell::new(cb)).into()
    }
}
impl ICoreWebView2AcceleratorKeyPressedEventHandler_Impl
    for AcceleratorKeyPressedEventHandler_Impl
{
    fn Invoke(
        &self,
        sender: Ref<'_, ICoreWebView2Controller>,
        args: Ref<'_, ICoreWebView2AcceleratorKeyPressedEventArgs>,
    ) -> Result<()> {
        (self.0.borrow_mut())(sender.cloned(), args.cloned())
    }
}

#[implement(ICoreWebView2DevToolsProtocolEventReceivedEventHandler)]
pub struct DevToolsProtocolEventReceivedEventHandler(
    RefCell<
        Box<
            dyn FnMut(
                Option<ICoreWebView2>,
                Option<ICoreWebView2DevToolsProtocolEventReceivedEventArgs>,
            ) -> Result<()>,
        >,
    >,
);
impl DevToolsProtocolEventReceivedEventHandler {
    pub fn create(
        cb: Box<
            dyn FnMut(
                Option<ICoreWebView2>,
                Option<ICoreWebView2DevToolsProtocolEventReceivedEventArgs>,
            ) -> Result<()>,
        >,
    ) -> ICoreWebView2DevToolsProtocolEventReceivedEventHandler {
        Self(RefCell::new(cb)).into()
    }
}
impl ICoreWebView2DevToolsProtocolEventReceivedEventHandler_Impl
    for DevToolsProtocolEventReceivedEventHandler_Impl
{
    fn Invoke(
        &self,
        sender: Ref<'_, ICoreWebView2>,
        args: Ref<'_, ICoreWebView2DevToolsProtocolEventReceivedEventArgs>,
    ) -> Result<()> {
        (self.0.borrow_mut())(sender.cloned(), args.cloned())
    }
}

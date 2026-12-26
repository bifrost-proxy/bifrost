use super::*;
use parking_lot::Mutex;

/// Minimal backend that relies on all default `ComputerBackend` trait methods.
pub(super) struct MinimalBackend {
    pub(super) calls: Mutex<Vec<String>>,
}

impl MinimalBackend {
    pub(super) fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
        }
    }
}

impl ComputerBackend for MinimalBackend {
    fn list_apps(&self) -> Result<Vec<AppSummary>> {
        Ok(vec![])
    }
    fn list_windows(&self) -> Result<Vec<WindowSummary>> {
        Ok(vec![])
    }
    fn activate_app(&self, _app: &str) -> Result<()> {
        Ok(())
    }
    fn get_ax_tree(
        &self,
        _app: Option<&str>,
        _pid: Option<u32>,
        _opts: AxQueryOptions,
    ) -> Result<AxSnapshot> {
        Ok(AxSnapshot::default())
    }
    fn screenshot(
        &self,
        _window_id: Option<u64>,
        _max_width: u32,
        _blocked_window_ids: &[u64],
    ) -> Result<ScreenshotOutput> {
        Ok(ScreenshotOutput {
            mime_type: "image/png".into(),
            data_base64: "AAAA".into(),
            ..ScreenshotOutput::default()
        })
    }
    fn click(&self, x: f64, y: f64, b: MouseButton, n: u32) -> Result<()> {
        self.calls.lock().push(format!("click:{x},{y},{b:?},{n}"));
        Ok(())
    }
    fn type_text(&self, t: &str) -> Result<()> {
        self.calls.lock().push(format!("type:{t}"));
        Ok(())
    }
    fn press_key(&self, c: &KeyChord) -> Result<()> {
        self.calls.lock().push(format!("press:{}", c.dom_key));
        Ok(())
    }
    fn scroll(&self, _x: Option<f64>, _y: Option<f64>, _d: ScrollDirection, _n: i32) -> Result<()> {
        Ok(())
    }
    fn drag(&self, fx: f64, fy: f64, tx: f64, ty: f64) -> Result<()> {
        self.calls.lock().push(format!("drag:{fx},{fy}->{tx},{ty}"));
        Ok(())
    }
    fn paste(&self, t: &str) -> Result<()> {
        self.calls.lock().push(format!("paste:{t}"));
        Ok(())
    }
}

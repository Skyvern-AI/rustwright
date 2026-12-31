use super::call_log::{CallLog, Event};
use super::{
    capture_screenshot_when_ready, checkpoint, duration_millis_u64, screenshot_capture_params_json,
    write_output_file, BrowserInner, LocatorSessionResolution, OperationDeadline, PageInner,
    RwError, RwResult,
};
use base64::Engine;
use futures_util::future::join_all;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;

/// A selector and its optional starting frame id and root node.
#[derive(Clone, Debug, Deserialize)]
pub struct ScreenshotLocator {
    pub selector: String,
    #[serde(default)]
    pub frame: Option<super::FrameScope>,
}

/// Options shared by the native screenshot bindings.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotOptions {
    pub path: Option<String>,
    pub full_page: Option<bool>,
    pub clip: Option<Value>,
    pub timeout: Option<f64>,
    #[serde(rename = "type")]
    pub image_type: Option<String>,
    pub quality: Option<u32>,
    pub omit_background: Option<bool>,
    /// Use `css` for one output pixel per CSS pixel. The default is `device`.
    pub scale: Option<String>,
    pub caret: Option<String>,
    pub animations: Option<String>,
    pub style: Option<String>,
    #[serde(default)]
    pub mask: Vec<ScreenshotLocator>,
    pub mask_color: Option<String>,
    pub target: Option<ScreenshotLocator>,
}

impl ScreenshotOptions {
    /// Also write the screenshot to this path.
    pub fn path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    /// Capture the entire scrollable page.
    pub fn full_page(mut self, full_page: bool) -> Self {
        self.full_page = Some(full_page);
        self
    }

    pub(super) fn from_args(
        path: Option<&str>,
        full_page: Option<bool>,
        clip_json: Option<&str>,
        timeout: Option<f64>,
        image_type: Option<&str>,
        quality: Option<u32>,
        omit_background: Option<bool>,
    ) -> RwResult<Self> {
        Ok(Self {
            path: path.map(str::to_owned),
            full_page,
            clip: clip_json.map(serde_json::from_str).transpose()?,
            timeout,
            image_type: image_type.map(str::to_owned),
            quality,
            omit_background,
            ..Self::default()
        })
    }
}

#[derive(Default)]
pub(super) struct Context {
    // Emulation overrides do not necessarily appear in the layout metrics.
    pub viewport: Option<(f64, f64, f64)>,
    pub has_touch: bool,
    // Only element captures have a scroll offset from the rectangle probe.
    pub element_scroll: Option<(f64, f64)>,
}

#[derive(Default, Deserialize)]
struct Sizes {
    viewport: (f64, f64),
    document: (f64, f64),
}

// A scrolling body can extend beyond the document size reported by CDP.
const PAGE_SIZES: &str = r#"(() => {
  if (!document.documentElement) return null;
  const roots = [document.documentElement, document.body].filter(Boolean);
  const extent = axis => Math.max(0, ...roots.map(node =>
    Math.max(node['scroll' + axis], node['offset' + axis] || 0, node['client' + axis])
  ));
  return {
    viewport: [window.innerWidth, window.innerHeight],
    document: [extent('Width'), extent('Height')],
  };
})()"#;

#[derive(Clone, Copy, Deserialize)]
struct Rect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    scale: Option<f64>,
}

const EPSILON: f64 = 0.001;
const EMPTY_CLIP: &str = "Clipped area is either empty or outside the resulting image";

impl Rect {
    fn trim(&mut self, width: f64, height: f64) {
        let right = (self.x + self.width).min(width);
        let bottom = (self.y + self.height).min(height);
        self.x = self.x.max(0.0);
        self.y = self.y.max(0.0);
        self.width = right - self.x;
        self.height = bottom - self.y;
    }

    fn enclose(&mut self, (scroll_x, scroll_y): (f64, f64)) {
        let x = self.x + scroll_x;
        let y = self.y + scroll_y;
        self.x = (x + EPSILON).floor();
        self.y = (y + EPSILON).floor();
        self.width = (x + self.width - EPSILON).ceil() - self.x;
        self.height = (y + self.height - EPSILON).ceil() - self.y;
    }
}

struct Request {
    clip: Option<Rect>,
    full_page: bool,
    css: bool,
}

#[derive(Debug, Default)]
struct Capture {
    clip: Option<Value>,
    beyond_viewport: bool,
}

fn number(value: &Value, field: &str) -> RwResult<f64> {
    value[field]
        .as_f64()
        .ok_or_else(|| RwError::Message(format!("Missing screenshot metric {field}")))
}

impl Request {
    fn new(options: &ScreenshotOptions) -> RwResult<Self> {
        if !matches!(
            options.animations.as_deref(),
            None | Some("allow" | "disabled")
        ) {
            return Err(RwError::Message(
                "animations: expected one of (disabled|allow)".into(),
            ));
        }
        if !matches!(options.caret.as_deref(), None | Some("hide" | "initial")) {
            return Err(RwError::Message(
                "caret: expected one of (hide|initial)".into(),
            ));
        }
        let clip = options.clip.as_ref().map(Rect::deserialize).transpose()?;
        if let Some(rect) = clip {
            for (name, size) in [("width", rect.width), ("height", rect.height)] {
                if size <= 0.0 {
                    return Err(RwError::Message(format!(
                        "Expected options.clip.{name} to be greater than 0."
                    )));
                }
            }
            if rect.scale.is_some_and(|scale| scale <= 0.0) {
                return Err(RwError::Message(
                    "Expected options.clip.scale to be greater than 0.".into(),
                ));
            }
        }
        let css = match options.scale.as_deref() {
            None | Some("device") => false,
            Some("css") => true,
            _ => {
                return Err(RwError::Message(
                    "scale: expected one of (css|device)".into(),
                ))
            }
        };
        Ok(Self {
            clip,
            full_page: options.full_page.unwrap_or(false),
            css,
        })
    }

    fn plain_viewport(&self) -> bool {
        self.clip.is_none() && !self.full_page && !self.css
    }

    fn needs_metrics(&self, context: &Context) -> bool {
        if self.plain_viewport() {
            return false;
        }
        if let (Some(_), Some((_, _, factor))) = (context.element_scroll, context.viewport) {
            return self.css && factor <= 0.0;
        }
        true
    }

    fn needs_sizes(&self, context: &Context) -> bool {
        self.full_page || (context.viewport.is_none() && !self.plain_viewport())
    }

    async fn measure(
        &self,
        page: &PageInner,
        context: &Context,
        sizes: Option<Sizes>,
        deadline: OperationDeadline,
    ) -> RwResult<Capture> {
        let document_clip = self.full_page || context.element_scroll.is_some();
        let need_scale = self.css && !context.viewport.is_some_and(|(_, _, factor)| factor > 0.0);
        if !self.needs_metrics(context) || (document_clip && sizes.is_some() && !need_scale) {
            return self.resolve(context, &Value::Null, &sizes.unwrap_or_default());
        }
        let mut losses = 0;
        let metrics = loop {
            let reply = page
                .browser
                .client
                .send(
                    "Page.getLayoutMetrics",
                    json!({}),
                    Some(&page.session_id),
                    deadline.remaining()?,
                )
                .await;
            match reply {
                Err(error)
                    if losses < super::ACTION_RESOLUTION_RETRY_LIMIT
                        && super::is_locator_wait_context_loss(&error) =>
                {
                    losses += 1;
                    if let Some(end) = super::locator_wait_terminal_error(page) {
                        return Err(end);
                    }
                    tokio::time::sleep(deadline.remaining_capped(Duration::from_millis(5))?).await;
                }
                result => break result?,
            }
        };
        // Chromium can still copy the old surface after its execution context is gone.
        let sizes = match sizes {
            Some(sizes) => sizes,
            None if self.needs_sizes(context) => {
                let layout = &metrics["cssLayoutViewport"];
                let content = &metrics["cssContentSize"];
                Sizes {
                    viewport: (
                        number(layout, "clientWidth")?,
                        number(layout, "clientHeight")?,
                    ),
                    document: (number(content, "width")?, number(content, "height")?),
                }
            }
            None => Sizes::default(),
        };
        self.resolve(context, &metrics, &sizes)
    }

    fn resolve(&self, context: &Context, metrics: &Value, sizes: &Sizes) -> RwResult<Capture> {
        // Without a clip Chromium copies the current visual surface, including its zoom.
        if self.plain_viewport() {
            return Ok(Capture::default());
        }
        let (width, height, factor) =
            context
                .viewport
                .unwrap_or((sizes.viewport.0, sizes.viewport.1, 0.0));
        let mut scale = self.clip.and_then(|clip| clip.scale).unwrap_or(1.0);
        if self.css {
            let device_scale = if factor > 0.0 {
                factor
            } else {
                let ratio = metrics["contentSize"]["width"].as_f64().unwrap_or(0.0)
                    / metrics["cssContentSize"]["width"].as_f64().unwrap_or(0.0);
                if ratio.is_finite() && ratio > 0.0 {
                    ratio
                } else {
                    1.0
                }
            };
            scale /= device_scale;
        }
        let mut rect = self.clip.unwrap_or(Rect {
            x: 0.0,
            y: 0.0,
            width,
            height,
            scale: None,
        });
        let beyond_viewport;
        if let Some(scroll) = context.element_scroll {
            beyond_viewport = rect.width > width || rect.height > height;
            rect.enclose(scroll);
        } else if self.full_page {
            let (document_width, document_height) = sizes.document;
            beyond_viewport = document_width > width || document_height > height;
            if self.clip.is_some() {
                rect.trim(document_width, document_height);
            } else {
                rect.width = document_width;
                rect.height = document_height;
            }
        } else {
            beyond_viewport = false;
            rect.trim(width, height);
            let visual = metrics
                .get("visualViewport")
                .unwrap_or(&metrics["cssVisualViewport"]);
            let zoom = number(visual, "scale")?;
            rect.x += number(visual, "pageX")?;
            rect.y += number(visual, "pageY")?;
            rect.width = (rect.width / zoom + EPSILON).floor();
            rect.height = (rect.height / zoom + EPSILON).floor();
            scale *= zoom;
        }
        if rect.width <= 0.0 || rect.height <= 0.0 {
            return Err(RwError::Message(EMPTY_CLIP.into()));
        }
        Ok(Capture {
            clip: Some(json!({
                "x": rect.x, "y": rect.y, "width": rect.width, "height": rect.height, "scale": scale
            })),
            beyond_viewport,
        })
    }
}

pub(super) const PROJECT_RECT: &str = r#"((rect, view) => ({
  x:rect.x, y:rect.y, width:rect.width, height:rect.height,
  scrollX:view.scrollX, scrollY:view.scrollY
}))"#;

pub(super) async fn probe(
    page: &Arc<PageInner>,
    locator_json: &str,
    index: usize,
    body: &str,
    scroll: bool,
    deadline: OperationDeadline,
) -> RwResult<(Value, LocatorSessionResolution)> {
    use super::{
        decode_runtime_serialized_value, evaluate_locator_action_with_deadline, EvaluationKind,
    };

    let (wire, resolution) = evaluate_locator_action_with_deadline(
        EvaluationKind::EngineRead,
        page,
        locator_json,
        index,
        body,
        deadline,
    )
    .await?;
    let mut state = decode_runtime_serialized_value(serde_json::from_str(&wire)?);
    let rect = &mut state["rect"];
    if rect.is_null() || !resolution.chain.framed() {
        return Ok((state, resolution));
    }
    let layout = resolution.owner_layout(page, scroll, deadline).await?;
    if layout.hidden {
        state["visible"] = false.into();
        state["rect"] = Value::Null;
    } else {
        rect["x"] = json!(rect["x"].as_f64().ok_or(RwError::LocatorMissing)? + layout.x);
        rect["y"] = json!(rect["y"].as_f64().ok_or(RwError::LocatorMissing)? + layout.y);
        rect["scrollX"] = json!(layout.scroll_x);
        rect["scrollY"] = json!(layout.scroll_y);
    }
    Ok((state, resolution))
}

// The receiver is the utility world's private serializer object. We know its
// handle before dispatch, even if the caller drops the future before the reply.
const PREPARE: &str = r#"async function({ style, hideCaret, disableAnimations, fonts, measure, watchFocus }) {
  const undo = [];
  const roots = [document];
  if (style || disableAnimations) {
    for (const root of roots) {
      const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT);
      for (let el = walker.nextNode(); el; el = walker.nextNode())
        if (el.shadowRoot) roots.push(el.shadowRoot);
    }
  }
  const hidden = new Set();
  const hideFocusedCaret = () => {
    // Follow focus through open shadow roots without walking a large document.
    let el = document.activeElement;
    while (el?.shadowRoot?.activeElement) el = el.shadowRoot.activeElement;
    if (el && (el.matches('input, textarea') || el.isContentEditable) && !hidden.has(el)) {
      hidden.add(el);
      const property = 'caret-color';
      const value = el.style.getPropertyValue(property);
      const priority = el.style.getPropertyPriority(property);
      const original = el.getAttribute('style');
      el.style.setProperty(property, 'transparent', 'important');
      const applied = el.getAttribute('style');
      undo.push(() => {
        if (el.getAttribute('style') === applied) {
          if (original === null) el.removeAttribute('style');
          else el.setAttribute('style', original);
        } else if (el.style.getPropertyValue(property) === 'transparent') {
          el.style.setProperty(property, value, priority);
        }
      });
    }
  };
  const restore = () => {
    for (const dispose of undo) {
      try { dispose(); } catch {}
    }
  };
  try {
    if (style) {
      const sheet = new CSSStyleSheet();
      sheet.replaceSync(style);
      for (const root of roots) {
        root.adoptedStyleSheets.push(sheet);
        undo.push(() => {
          const i = root.adoptedStyleSheets.indexOf(sheet);
          if (i >= 0) root.adoptedStyleSheets.splice(i, 1);
        });
      }
    }
    if (hideCaret) hideFocusedCaret();
    if (disableAnimations) {
      const resume = new Set();
      const play = () => {
        for (const animation of resume) {
          try { animation.play(); } catch {}
        }
      };
      try {
        for (const root of roots) {
          const stop = () => {
            for (const animation of root.getAnimations()) {
              if (!animation.effect || animation.playbackRate === 0 || resume.has(animation)) continue;
              if (typeof ScrollTimeline !== 'undefined' && animation.timeline instanceof ScrollTimeline) continue;
              try {
                if (Number.isFinite(animation.effect.getComputedTiming().endTime)) {
                  animation.finish();
                } else {
                  animation.cancel();
                  resume.add(animation);
                }
              } catch {}
            }
          };
          root.addEventListener('transitionrun', stop);
          root.addEventListener('animationstart', stop);
          undo.push(() => {
            root.removeEventListener('transitionrun', stop);
            root.removeEventListener('animationstart', stop);
          });
          stop();
        }
      } finally {
        undo.push(play);
      }
    }
  } catch (error) {
    restore();
    throw error;
  }
  if (undo.length) this.restoreScreenshot = restore;
  // A settled promise wins the race. Only a pending font load needs another call.
  const pending = fonts && document.fonts && await Promise.race([document.fonts.ready, null]) === null;
  if (hideCaret && (pending || watchFocus || undo.length)) {
    for (const root of roots) {
      root.addEventListener('focusin', hideFocusedCaret, true);
      undo.push(() => root.removeEventListener('focusin', hideFocusedCaret, true));
    }
    this.restoreScreenshot = restore;
  }
  return { changed: !!undo.length, pending, sizes: measure && !pending ? __SIZES__ : null };
}"#;

const MASK: &str = r#"function(elements, color) {
  const boxes = elements.map(el => el.getBoundingClientRect()).filter(r => r.width && r.height);
  if (!boxes.length) return;
  const host = document.createElement('div');
  const shadow = host.attachShadow({ mode: 'closed' });
  host.style.cssText = `all:initial!important; position:absolute!important; inset:0 auto auto 0!important;
    display:block!important; width:0!important; height:0!important; overflow:visible!important;
    pointer-events:none!important; z-index:2147483647!important; forced-color-adjust:none!important;`;
  if (host.showPopover) host.popover = 'manual';
  this.removeScreenshotMask = () => host.remove();
  document.documentElement.appendChild(host);
  if (host.showPopover) host.showPopover();
  const origin = host.getBoundingClientRect();
  for (const box of boxes) {
    const overlay = document.createElement('div');
    overlay.style.cssText = `position:absolute; left:${box.x - origin.x}px; top:${box.y - origin.y}px;
      width:${box.width}px; height:${box.height}px; forced-color-adjust:none;`;
    overlay.style.backgroundColor = color;
    shadow.appendChild(overlay);
  }
}"#;

const RESTORE: &str = r#"function() {
  try { this.removeScreenshotMask?.(); }
  finally {
    delete this.removeScreenshotMask;
    const restore = this.restoreScreenshot;
    delete this.restoreScreenshot;
    restore?.();
  }
}"#;

struct Frame {
    id: String,
    session: String,
    holder: Option<(super::World, String)>,
    changed: bool,
    pending_fonts: bool,
    sizes: Option<Sizes>,
}

impl Frame {
    fn new(id: &str, session: &str) -> Self {
        Self {
            id: id.into(),
            session: session.into(),
            holder: None,
            changed: false,
            pending_fonts: false,
            sizes: None,
        }
    }

    async fn call(
        &self,
        page: &PageInner,
        function: &str,
        argument: Value,
        deadline: OperationDeadline,
    ) -> RwResult<Value> {
        let client = &page.browser.client;
        let (world, id) = self
            .holder
            .as_ref()
            .ok_or(RwError::ExecutionContextDestroyed)?;
        page.check_route(&self.session)?;
        let reply = world
            .until_retired(client.send(
                "Runtime.callFunctionOn",
                json!({
                    "objectId": id, "functionDeclaration": function,
                    "arguments": [{"value": argument}], "awaitPromise": true, "returnByValue": true,
                }),
                Some(&self.session),
                deadline.remaining()?,
            ))
            .await
            .map_err(|error| {
                if super::is_locator_wait_context_loss(&error)
                    || super::stale_evaluation_object(&error)
                {
                    client.worlds().lock().unwrap().retire(world);
                }
                error
            })?;
        let result = super::check_evaluation_reply(
            client,
            &self.session,
            &reply,
            super::ExceptionStack::Raw,
        )?;
        Ok(result["value"].clone())
    }

    async fn connect(
        &mut self,
        page: &Arc<PageInner>,
        deadline: OperationDeadline,
    ) -> RwResult<()> {
        let client = &page.browser.client;
        let route = page.resolve_frame(Some(&self.id), deadline, false).await?;
        if route.session_id != self.session {
            return Err(RwError::FrameOwnershipChanged);
        }
        let (world, _) =
            super::execution_context_for_locator_resolution(page, &route, deadline).await?;
        let id = super::world_codec(client, &world, None, None, deadline)
            .await
            .map_err(|error| {
                if super::is_locator_wait_context_loss(&error) {
                    client.worlds().lock().unwrap().retire(&world);
                }
                error
            })?;
        route.check(page)?;
        self.holder = Some((world, id));
        Ok(())
    }

    async fn prepare(
        &mut self,
        page: &Arc<PageInner>,
        options: &ScreenshotOptions,
        fonts: bool,
        measure: bool,
        deadline: OperationDeadline,
    ) -> RwResult<()> {
        self.connect(page, deadline).await?;
        self.changed = true;
        let args = json!({
            "style": options.style,
            "hideCaret": options.caret.as_deref() != Some("initial"),
            "disableAnimations": options.animations.as_deref() == Some("disabled"),
            "fonts": fonts, "measure": measure,
            "watchFocus": options.target.is_some() || !options.mask.is_empty(),
        });
        let script = PREPARE.replace("__SIZES__", if measure { PAGE_SIZES } else { "null" });
        let result = self.call(page, &script, args, deadline).await?;
        self.changed = result["changed"] == true;
        self.pending_fonts = result["pending"] == true;
        self.sizes = serde_json::from_value(result["sizes"].clone())?;
        Ok(())
    }

    async fn wait_for_fonts(
        &mut self,
        page: &Arc<PageInner>,
        measure: bool,
        deadline: OperationDeadline,
    ) -> RwResult<()> {
        let sizes = if measure { PAGE_SIZES } else { "null" };
        let script = format!("async function() {{ await document.fonts.ready; return {sizes}; }}");
        let result = self.call(page, &script, Value::Null, deadline).await?;
        self.sizes = serde_json::from_value(result)?;
        Ok(())
    }

    async fn mask(
        &mut self,
        page: &Arc<PageInner>,
        queries: &[LocatorSessionResolution],
        color: &str,
        deadline: OperationDeadline,
    ) -> RwResult<()> {
        if self.holder.is_none() {
            self.connect(page, deadline).await?;
        }
        let (world, id) = self
            .holder
            .as_ref()
            .ok_or(RwError::ExecutionContextDestroyed)?;
        // Use the same query factory as locator reads. It owns the frame's ARIA references.
        let Some(template) = queries
            .iter()
            .map(|query| super::locator_template(&query.locator_json, ""))
            .max_by_key(|template| template.kind)
        else {
            return Ok(());
        };
        let client = &page.browser.client;
        let mut temp = super::TemporaryObjects::new(client, &self.session);
        let mut args = vec![json!({"value":color})];
        let mut specs = Vec::new();
        for route in queries {
            route.check(page)?;
            if route.chain.root.is_some() || route.engine_world()? == Some(super::WorldKind::Main) {
                args.extend(
                    super::adopt_matches(page, route, world, &mut temp, None, deadline).await?,
                );
            } else {
                specs.push(route.locator_json.as_str());
            }
        }
        let script = format!(
            "function(color, ...nodes) {{ const api = this.locators[{}](document); \
             const elements = [{}].flatMap(spec => api.all(spec)).concat(nodes); \
             return ({MASK}).call(this, elements, color); }}",
            template.kind,
            specs.join(",")
        );
        for route in queries {
            route.check(page)?;
        }
        self.changed = true;
        let (reply, _) = super::send_serialized_evaluate(
            client,
            world,
            id,
            &script,
            Some(template.runtime()),
            deadline,
            Value::Array(args),
            true,
            false,
            None,
            None,
        )
        .await?;
        super::check_evaluation_reply(client, &self.session, &reply, super::ExceptionStack::Raw)?;
        Ok(())
    }
}

// A navigation may leave a live context in a renderer that no longer answers.
// Listen before submitting work, including while creating a lazy utility world.
async fn stalled(page: &PageInner, id: &str, session: &str, cursor: u64) -> RwResult<()> {
    loop {
        let change = {
            let mut log = page.browser.client.event_log.lock().unwrap();
            if log.active_dialogs.contains_key(session)
                || log.active_dialogs.contains_key(&page.session_id)
            {
                return Ok(());
            }
            let docs = log.documents.page(&page.session_id)?;
            if docs.local_frame_revision(id, session).is_none()
                || docs.evaluation_stalled(id, &docs.main_frame, cursor)
            {
                return Ok(());
            }
            docs.changed.clone().notified_owned()
        };
        change.await;
    }
}

fn timeout(deadline: OperationDeadline, reason: &str) -> RwError {
    let ms = super::duration_millis_u64(deadline.timeout);
    let message = format!("Timeout {ms}ms exceeded.\nCall log:\n  - {reason}");
    super::ActionTimeoutError::from_attempt_raw_json(
        "screenshot",
        "screenshot",
        json!({"message":message}).to_string(),
        &Value::Null,
        None,
        super::FillAttemptEvidence::Resolve,
    )
    .into()
}

async fn prepare_frames(
    page: &Arc<PageInner>,
    frames: &mut Vec<Frame>,
    options: &ScreenshotOptions,
    font_frame: Option<&str>,
    measure: bool,
    deadline: OperationDeadline,
) -> RwResult<u64> {
    let (cursor, main) = {
        let mut log = page.browser.client.event_log.lock().unwrap();
        let cursor = log.cursor();
        let docs = log.documents.page(&page.session_id)?;
        frames.extend(
            docs.local_frames()
                .map(|(id, session)| Frame::new(id, session)),
        );
        (cursor, docs.main_frame.clone())
    };
    let font_frame = font_frame.unwrap_or(&main);
    join_all(frames.iter_mut().map(|frame| {
        let main_frame = frame.id == main;
        let fonts = frame.id == font_frame;
        async move {
            let id = frame.id.clone();
            let session = frame.session.clone();
            let prepare = frame.prepare(page, options, fonts, main_frame && measure, deadline);
            let remaining = deadline
                .at
                .saturating_duration_since(tokio::time::Instant::now());
            let limit = if main_frame {
                remaining
            } else {
                (remaining / 2).min(Duration::from_millis(500))
            };
            tokio::select! {
                biased;
                _ = stalled(page, &id, &session, cursor) => (),
                _ = tokio::time::timeout(limit, prepare) => (),
            }
        }
    }))
    .await;

    if let Some(frame) = frames.iter_mut().find(|frame| frame.pending_fonts) {
        let id = frame.id.clone();
        let session = frame.session.clone();
        let measure = measure && id == main;
        tokio::select! {
            biased;
            _ = stalled(page, &id, &session, cursor) => (),
            result = frame.wait_for_fonts(page, measure, deadline) => {
                if matches!(result, Err(RwError::Timeout(_))) || deadline.remaining().is_err() {
                    return Err(timeout(deadline, "waiting for fonts to load..."));
                }
            }
        }
    }
    Ok(cursor)
}

async fn mask_elements(
    page: &Arc<PageInner>,
    frames: &mut Vec<Frame>,
    options: &ScreenshotOptions,
    pins: &mut Vec<LocatorSessionResolution>,
    deadline: OperationDeadline,
) -> RwResult<()> {
    if options.mask.is_empty() {
        return Ok(());
    }
    let color = options
        .mask_color
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("#FF00FF");
    let mut groups =
        std::collections::HashMap::<(String, String), Vec<LocatorSessionResolution>>::new();
    for mask in &options.mask {
        let compiled = super::compile_selector(&mask.selector, mask.frame.as_ref())?;
        let route =
            super::resolve_locator_action_session(page.clone(), compiled.wire(false), deadline)
                .await?;
        if route.chain.missing {
            continue;
        }
        let id = route.frame_id.clone();
        groups
            .entry((id, route.session_id.clone()))
            .or_default()
            .push(route);
    }
    let cursor = page.browser.client.event_cursor();
    for ((id, session), queries) in groups {
        // An iframe may have attached while the page was loading fonts.
        let index = frames
            .iter()
            .position(|f| {
                f.id == id
                    && f.session == session
                    && !f
                        .holder
                        .as_ref()
                        .is_some_and(|(world, _)| world.state.lock().unwrap().gone)
            })
            .unwrap_or_else(|| {
                frames.push(Frame::new(&id, &session));
                frames.len() - 1
            });
        let frame = &mut frames[index];
        tokio::select! {
            biased;
            result = stalled(page, &id, &session, cursor) => {
                result?;
                page.check_frame_attached(&id)?;
                return Err(RwError::Message("Cannot apply a screenshot mask while the frame is unavailable".into()));
            }
            result = frame.mask(page, &queries, color, deadline) => {
                result?;
                pins.push(queries[0].clone());
            }
        }
    }
    Ok(())
}

enum ElementClip {
    Ready(Rect, (f64, f64), LocatorSessionResolution),
    Retry(&'static str, tokio::time::Instant),
}

fn element_timeout(deadline: OperationDeadline, reason: &str, log: &mut CallLog<'_>) -> RwError {
    if log.is_empty() {
        return timeout(deadline, reason);
    }
    log.push(Event::WaitState(reason.to_owned()));
    RwError::WaitTimeout(duration_millis_u64(deadline.timeout), log.render())
}

async fn element_clip(
    page: &Arc<PageInner>,
    locator: &str,
    deadline: OperationDeadline,
    log: &mut CallLog<'_>,
) -> RwResult<ElementClip> {
    let script = super::locator_probe_state_body(
        r#"{"project_rect":true,"scroll":true,"stable":true,"stable_position_required":false}"#,
    )?;
    let mut reason = "no element matched";
    loop {
        let (state, route) = match probe(page, locator, 0, &script.body, true, deadline).await {
            Err(RwError::Timeout(_)) => return Err(element_timeout(deadline, reason, log)),
            result => result?,
        };
        if let Some(error) = super::strict_violation_error(&state, true, "screenshot") {
            return Err(error);
        }
        let rect = &state["rect"];
        reason = if state["count"] == 0 {
            "no element matched"
        } else if state["visible"] != true
            || state["has_layout"] != true
            || number(rect, "width")? <= 0.0
            || number(rect, "height")? <= 0.0
        {
            "element is not visible"
        } else if state["stable"] != true {
            "element is not stable"
        } else {
            return Ok(ElementClip::Ready(
                Rect::deserialize(rect)?,
                (number(rect, "scrollX")?, number(rect, "scrollY")?),
                route,
            ));
        };
        let delay = deadline
            .remaining_capped(Duration::from_millis(20))
            .map_err(|_| element_timeout(deadline, reason, log))?;
        let next = tokio::time::Instant::now() + delay;
        if !page.handlers.can_run() {
            tokio::time::sleep_until(next).await;
        }
        // A handler can be registered while this probe or its delay is pending.
        if page.handlers.can_run() {
            return Ok(ElementClip::Retry(reason, next));
        }
    }
}

struct ScreenshotRestoreGuard {
    page: Arc<PageInner>,
    lock: Option<tokio::sync::OwnedMutexGuard<()>>,
    frames: Vec<Frame>,
    commands: Vec<(&'static str, Value)>,
}

impl ScreenshotRestoreGuard {
    async fn retry(
        mut self,
        next: tokio::time::Instant,
        deadline: OperationDeadline,
    ) -> RwResult<()> {
        let page = self.page.clone();
        let reply = self.start(true);
        drop(self);
        // On a retry the next handler must see a restored document. Successful
        // captures can still overlap their restoration with image decoding.
        let ready = async {
            if let Some(reply) = reply {
                reply.await.map_err(|_| RwError::Cancelled)??;
            }
            tokio::time::sleep_until(next).await;
            deadline.remaining().map(drop)
        };
        tokio::time::timeout_at(deadline.at, page.until_closed(ready))
            .await
            .map_err(|_| super::locator_wait_timeout(deadline.timeout))?
    }

    fn start(&mut self, retry: bool) -> Option<oneshot::Receiver<RwResult<()>>> {
        if self.commands.is_empty() && !self.frames.iter().any(|frame| frame.changed) {
            return None;
        }
        let lock = self.lock.take()?;
        // Enqueue synchronously, even in Drop, before the caller can issue its next
        // page action. A cancelled caller need not stay alive to drain the replies.
        let page = Arc::clone(&self.page);
        let client = &page.browser.client;
        let mut documents = Vec::new();
        for frame in self.frames.iter().filter(|frame| frame.changed) {
            let Some((_, id)) = &frame.holder else {
                continue;
            };
            let params =
                json!({"objectId":id, "functionDeclaration":RESTORE, "returnByValue":true});
            documents.push(client.enqueue(
                "Runtime.callFunctionOn",
                params,
                Some(&frame.session),
                Duration::from_millis(500),
            ));
        }
        let commands = self
            .commands
            .drain(..)
            .map(|(method, params)| {
                client.enqueue(
                    method,
                    params,
                    Some(&page.session_id),
                    Duration::from_secs(5),
                )
            })
            .collect::<Vec<_>>();
        let (done, reply) = oneshot::channel();
        self.page.browser.runtime.spawn(async move {
            // The document may already be gone. Browser overrides outlive it.
            let documents = join_all(
                documents
                    .into_iter()
                    .map(|command| async move { command?.wait().await }),
            );
            let overrides = join_all(
                commands
                    .into_iter()
                    .map(|command| async move { command?.wait().await }),
            );
            let (documents, results) = tokio::join!(documents, overrides);
            page.background_override_active
                .store(false, Ordering::SeqCst);
            drop(lock);
            let mut result = results.into_iter().try_for_each(|result| result.map(drop));
            if retry && result.is_ok() {
                // A destroyed document has nothing left to restore. A failed
                // restore in a live document must not expose it to a handler.
                result = documents.into_iter().try_for_each(|reply| match reply {
                    Err(e) if super::is_locator_wait_context_loss(&e) => Ok(()),
                    Err(e) => Err(e),
                    Ok(value) => match value.get("exceptionDetails") {
                        Some(details) => Err(RwError::JavaScript(
                            super::runtime_exception_message(details),
                        )),
                        None => Ok(()),
                    },
                });
            }
            let _ = done.send(result);
        });
        Some(reply)
    }
}

impl Drop for ScreenshotRestoreGuard {
    fn drop(&mut self) {
        drop(self.start(false));
    }
}

pub(super) async fn page_screenshot_async(
    page: Arc<PageInner>,
    options: ScreenshotOptions,
    mut context: Context,
) -> RwResult<Vec<u8>> {
    let deadline = OperationDeadline::new(BrowserInner::command_timeout(options.timeout));
    let image_type = options.image_type.as_deref().unwrap_or("png");
    let mut request = Request::new(&options)?;
    let client = Arc::clone(&page.browser.client);
    let session_id = page.session_id.clone();
    let transparent_background = options.omit_background.unwrap_or(false) && image_type != "jpeg";
    let mut log = CallLog::default();
    let capture_result = async {
        let target = options
            .target
            .as_ref()
            .map(|target| super::compile_selector(&target.selector, target.frame.as_ref()))
            .transpose()?;
        let mut pins = Vec::new();
        let (mut restore, document_cursor) = loop {
            if target.is_some() {
                checkpoint::check(&page, Some(deadline), None, &mut log).await?;
            }
            let lock = tokio::time::timeout_at(deadline.at, checkpoint::lock_screenshot(&page))
                .await
                .map_err(|_| super::locator_wait_timeout(deadline.timeout))?;
            let mut restore = ScreenshotRestoreGuard {
                page: Arc::clone(&page),
                lock: Some(lock),
                frames: Vec::new(),
                commands: Vec::new(),
            };
            let font_frame = match &target {
                Some(target)
                    if target.spec()["kind"] == "frame"
                        || target.spec().get("start").is_some()
                        || super::aria::has_ref(target.wire(true)) =>
                {
                    Some(
                        super::resolve_locator_action_session(
                            page.clone(),
                            target.wire(true),
                            deadline,
                        )
                        .await?
                        .frame_id,
                    )
                }
                _ => None,
            };
            let document_cursor = prepare_frames(
                &page,
                &mut restore.frames,
                &options,
                font_frame.as_deref(),
                request.needs_sizes(&context) || (target.is_some() && context.viewport.is_none()),
                deadline,
            )
            .await?;
            if let Some(target) = &target {
                match element_clip(&page, target.wire(true), deadline, &mut log)
                    .await
                    .map_err(|error| super::named_strict_error(error, target.source()))?
                {
                    ElementClip::Ready(clip, scroll, route) => {
                        pins.push(route);
                        request.clip = Some(clip);
                        context.element_scroll = Some(scroll);
                    }
                    ElementClip::Retry(reason, next) => {
                        restore
                            .retry(next, deadline)
                            .await
                            .map_err(|error| match error {
                                RwError::Timeout(_) => element_timeout(deadline, reason, &mut log),
                                other => other,
                            })?;
                        continue;
                    }
                }
            }
            break (restore, document_cursor);
        };
        let sizes = restore
            .frames
            .iter_mut()
            .find_map(|frame| frame.sizes.take());
        let capture = request.measure(&page, &context, sizes, deadline).await?;
        if transparent_background {
            let method = "Emulation.setDefaultBackgroundColorOverride";
            page.background_override_active
                .store(true, Ordering::SeqCst);
            restore.commands.push((method, json!({})));
            client
                .send_raw_params_json(
                    method,
                    "{\"color\":{\"r\":0,\"g\":0,\"b\":0,\"a\":0}}",
                    Some(&session_id),
                    deadline.remaining()?,
                )
                .await?;
        }
        mask_elements(&page, &mut restore.frames, &options, &mut pins, deadline).await?;
        let params = screenshot_capture_params_json(
            image_type,
            capture.beyond_viewport,
            options.quality,
            capture.clip.as_ref(),
        )?;
        if capture.beyond_viewport && context.has_touch {
            restore.commands.push((
                "Emulation.setTouchEmulationEnabled",
                json!({"enabled":true}),
            ));
        }
        let check_pins = || {
            for pin in &pins {
                if let Err(error) = pin.check(&page) {
                    page.check_frame_attached(&pin.frame_id)?;
                    return Err(error);
                }
            }
            Ok(())
        };
        check_pins()?;
        let result =
            capture_screenshot_when_ready(&client, &session_id, &params, deadline, document_cursor)
                .await
                .map_err(|error| {
                    if super::is_screenshot_without_frame_error(&error)
                        && super::main_frame_navigated_since(&client, &session_id, document_cursor)
                    {
                        RwError::Message("Cannot take a screenshot while page is navigating".into())
                    } else {
                        error
                    }
                })?;
        check_pins()?;
        Ok((result, restore))
    }
    .await;
    let (result, mut restore) = capture_result.map_err(|error| match error {
        RwError::Timeout(_) => {
            checkpoint::with_log(super::locator_wait_timeout(deadline.timeout), &log)
        }
        other => other,
    })?;
    let reply = restore.start(false);
    drop(restore);
    let base64_data = result.get("data").and_then(Value::as_str).unwrap_or("");
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(base64_data)
        .map_err(|error| RwError::Message(error.to_string()))?;
    if let Some(reply) = reply {
        // A late restore keeps the lock but does not cost the caller a successful picture.
        if let Ok(Ok(restored)) = tokio::time::timeout_at(deadline.at, reply).await {
            restored?;
        }
    }
    if let Some(path) = options.path {
        let path_bytes = bytes.clone();
        tokio::task::spawn_blocking(move || write_output_file(&path, &path_bytes))
            .await
            .map_err(|error| RwError::Message(error.to_string()))??;
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metrics() -> Value {
        json!({
            "cssLayoutViewport": {"clientWidth": 485, "clientHeight": 485},
            "visualViewport": {"pageX": 30, "pageY": 1500, "scale": 1},
            "cssContentSize": {"width": 700, "height": 2100},
            "contentSize": {"width": 1400, "height": 4200},
        })
    }

    fn capture(options: Value, context: &Context, metrics: &Value) -> RwResult<Capture> {
        let request = Request::new(&serde_json::from_value(options)?)?;
        let sizes = Sizes {
            viewport: (500.0, 500.0),
            document: (700.0, 2100.0),
        };
        request.resolve(context, metrics, &sizes)
    }

    #[test]
    fn viewport_clips_follow_scroll_and_trim_both_edges() {
        let context = Context::default();
        let plain = Request::new(&ScreenshotOptions::default()).unwrap();
        assert!(!plain.needs_metrics(&context));
        assert!(!plain.needs_sizes(&context));
        let css = Request::new(&ScreenshotOptions {
            scale: Some("css".into()),
            ..ScreenshotOptions::default()
        })
        .unwrap();
        assert!(css.needs_sizes(&context));
        assert!(!css.needs_sizes(&Context {
            viewport: Some((500.0, 500.0, 1.0)),
            ..Context::default()
        }));
        assert!(plain
            .resolve(&context, &Value::Null, &Sizes::default())
            .unwrap()
            .clip
            .is_none());

        let result = capture(
            json!({"clip": {"x": 50, "y": 450, "width": 1000, "height": 100}}),
            &context,
            &metrics(),
        )
        .unwrap();
        assert_eq!(
            result.clip.unwrap(),
            json!({"x": 80.0, "y": 1950.0, "width": 450.0, "height": 50.0, "scale": 1.0})
        );
        assert!(!result.beyond_viewport);
    }

    #[test]
    fn visual_zoom_and_device_scale_are_independent() {
        let mut layout = metrics();
        layout["visualViewport"]["scale"] = json!(1.5);
        let result = capture(
            json!({"clip": {"x": -5, "y": 20, "width": 105, "height": 30}, "scale": "css"}),
            &Context::default(),
            &layout,
        )
        .unwrap();
        assert_eq!(
            result.clip.unwrap(),
            json!({"x": 30.0, "y": 1520.0, "width": 66.0, "height": 20.0, "scale": 0.75})
        );

        let context = Context {
            viewport: Some((40.0, 30.0, 2.0)),
            ..Context::default()
        };
        layout["visualViewport"]["scale"] = json!(1);
        layout["contentSize"]["width"] = json!(700);
        let result = capture(json!({"scale": "css"}), &context, &layout).unwrap();
        assert_eq!(
            result.clip.unwrap(),
            json!({"x": 30.0, "y": 1500.0, "width": 40.0, "height": 30.0, "scale": 0.5})
        );
    }

    #[test]
    fn invalid_or_disjoint_clips_fail_before_capture() {
        for (width, height, expected) in [
            (-1, 10, "Expected options.clip.width to be greater than 0."),
            (10, 0, "Expected options.clip.height to be greater than 0."),
            (10, 10, EMPTY_CLIP),
        ] {
            let error = capture(
                json!({"clip": {"x": 0, "y": 500, "width": width, "height": height}}),
                &Context::default(),
                &metrics(),
            )
            .unwrap_err();
            assert_eq!(error.to_string(), expected);
        }
    }

    #[test]
    fn element_uses_scroll_from_the_probe_and_rounds_document_edges_outward() {
        let context = Context {
            element_scroll: Some((10.25, 1500.5)),
            viewport: Some((500.0, 500.0, 2.0)),
            ..Context::default()
        };
        let options = json!({
            "clip": {"x": 10.15, "y": 9.8, "width": 52.3, "height": 22.2},
            "scale": "css",
        });
        let request = Request::new(&serde_json::from_value(options).unwrap()).unwrap();
        assert!(!request.needs_metrics(&context));
        let result = request
            .resolve(&context, &Value::Null, &Sizes::default())
            .unwrap();
        assert_eq!(
            result.clip.unwrap(),
            json!({"x": 20.0, "y": 1510.0, "width": 53.0, "height": 23.0, "scale": 0.5})
        );
        assert!(!result.beyond_viewport);

        let rotated = capture(
            json!({"clip": {"x": 75.66, "y": 85.41, "width": 128.18, "height": 128.18}}),
            &context,
            &Value::Null,
        )
        .unwrap();
        assert_eq!(
            rotated.clip.unwrap(),
            json!({"x": 85.0, "y": 1585.0, "width": 130.0, "height": 130.0, "scale": 1.0})
        );

        let result = capture(
            json!({"clip": {"x": -10.25, "y": -50.5, "width": 602, "height": 602}}),
            &context,
            &Value::Null,
        )
        .unwrap();
        assert_eq!(
            result.clip.unwrap(),
            json!({"x": 0.0, "y": 1450.0, "width": 602.0, "height": 602.0, "scale": 1.0})
        );
        assert!(result.beyond_viewport);
    }

    #[test]
    fn full_page_clips_use_document_bounds_and_ignore_visual_zoom() {
        let mut layout = metrics();
        layout["visualViewport"]["scale"] = json!(2);
        layout["cssContentSize"] = json!({"width": 500, "height": 500});
        let result = capture(
            json!({"fullPage": true, "clip": {"x": 650, "y": 2040, "width": 100, "height": 100}}),
            &Context::default(),
            &layout,
        )
        .unwrap();
        assert_eq!(
            result.clip.unwrap(),
            json!({"x": 650.0, "y": 2040.0, "width": 50.0, "height": 60.0, "scale": 1.0})
        );
        assert!(result.beyond_viewport);

        let request = Request::new(&ScreenshotOptions {
            full_page: Some(true),
            ..ScreenshotOptions::default()
        })
        .unwrap();
        let context = Context {
            viewport: Some((500.0, 500.0, 1.0)),
            ..Context::default()
        };
        assert!(request.needs_sizes(&context));
        let sizes = Sizes {
            viewport: (485.0, 485.0),
            document: (500.0, 500.0),
        };
        let result = request.resolve(&context, &layout, &sizes).unwrap();
        assert!(!result.beyond_viewport);
        assert_eq!(result.clip.unwrap()["height"], 500.0);
    }
}

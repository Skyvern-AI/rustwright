use super::{OperationDeadline, PageInner, RwError, RwResult};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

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
}

impl ScreenshotOptions {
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
            scale: None,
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
  const roots = [document.documentElement, document.body].filter(Boolean);
  const extent = axis => Math.max(0, ...roots.map(node =>
    Math.max(node['scroll' + axis], node['offset' + axis] || 0, node['client' + axis])
  ));
  return {
    viewport: [window.innerWidth, window.innerHeight],
    document: [extent('Width'), extent('Height')],
  };
})()"#;

async fn size_context(
    page: &Arc<PageInner>,
    deadline: OperationDeadline,
) -> RwResult<(super::World, Value)> {
    let session = &page.session_id;
    super::reconcile_frame_cache_invalidations(page);
    super::ensure_frame_tree_session_after_reconcile(
        page,
        session,
        deadline,
        deadline.remaining()?,
    )
    .await?;
    let frame_id = page
        .main_frame_id(&page.browser.client, session, deadline.remaining()?)
        .await?;
    let resolution = super::LocatorSessionResolution {
        frame_scope: None,
        session_id: session.clone(),
        frame_id: Some(frame_id),
        locator_json: String::new(),
        ownership_generation: page.frame_state.lock().unwrap().frame_ownership_generation,
    };
    super::execution_context_for_locator_resolution(page, &resolution, deadline).await
}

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

pub(super) struct Request {
    clip: Option<Rect>,
    full_page: bool,
    css: bool,
}

#[derive(Debug, Default)]
pub(super) struct Capture {
    pub clip: Option<Value>,
    pub beyond_viewport: bool,
}

fn number(value: &Value, field: &str) -> RwResult<f64> {
    value[field]
        .as_f64()
        .ok_or_else(|| RwError::Message(format!("Missing screenshot metric {field}")))
}

impl Request {
    pub fn new(options: &ScreenshotOptions) -> RwResult<Self> {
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

    pub fn needs_metrics(&self, context: &Context) -> bool {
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

    pub async fn measure(
        &self,
        page: &Arc<PageInner>,
        context: &Context,
        deadline: OperationDeadline,
    ) -> RwResult<Capture> {
        if !self.needs_metrics(context) {
            return self.resolve(context, &Value::Null, &Sizes::default());
        }
        let client = &page.browser.client;
        let session = Some(page.session_id.as_str());
        let context_id = if self.needs_sizes(context) {
            Some(size_context(page, deadline).await?)
        } else {
            None
        };
        let metrics = client.send(
            "Page.getLayoutMetrics",
            json!({}),
            session,
            deadline.remaining()?,
        );
        let Some((world, context_id)) = context_id else {
            return self.resolve(context, &metrics.await?, &Sizes::default());
        };
        let sizes = client.send(
            "Runtime.evaluate",
            json!({"contextId": context_id, "expression": PAGE_SIZES, "returnByValue": true}),
            session,
            deadline.remaining()?,
        );
        let (metrics, result) = tokio::try_join!(metrics, sizes).map_err(|error| {
            if super::is_locator_wait_context_loss(&error) {
                client.worlds().lock().unwrap().retire(&world);
            }
            error
        })?;
        let sizes = serde_json::from_str(&super::runtime_result_to_json(
            client,
            &page.session_id,
            &result,
        )?)?;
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

// Read the accessible frame offsets and the main scroll in the same layout as the box.
// At a cross-origin boundary, continue in the owner's utility world.
pub(super) const PROJECT_RECT: &str = r#"((rect, view, frame) => {
  let { x, y, width, height } = rect;
  let traversed = 0;
  while (frame || view !== view.top) {
    if (!frame) {
      frame = view.frameElement;
      if (!frame) return { x, y, width, height, traversed };
      traversed++;
    }
    view = frame.ownerDocument.defaultView;
    const box = frame.getBoundingClientRect();
    const style = view.getComputedStyle(frame);
    x += box.x + frame.clientLeft + parseFloat(style.paddingLeft);
    y += box.y + frame.clientTop + parseFloat(style.paddingTop);
    frame = null;
  }
  return { x, y, width, height, scrollX: view.scrollX, scrollY: view.scrollY };
})"#;

#[cfg(feature = "python")]
pub(super) async fn probe(
    page: &Arc<PageInner>,
    locator_json: &str,
    index: usize,
    body: &str,
    scroll: bool,
    deadline: OperationDeadline,
) -> RwResult<String> {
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
    if rect.is_null() || rect["scrollX"].is_number() {
        return Ok(wire);
    }

    let scope = resolution.frame_scope.as_deref().unwrap_or(&Value::Null);
    let owners = super::frame_owner_specs_for_point_translation(scope, None);
    let mut owners = owners.into_iter().rev();
    while let Some(traversed) = rect["traversed"].as_u64() {
        let (owner, index) = owners.nth(traversed as usize).ok_or_else(|| {
            RwError::Message("Could not locate the main viewport for the element".into())
        })?;
        let body = format!(
            r#"
const frame = matches.filter(node => node.tagName === 'IFRAME' || node.tagName === 'FRAME').at({index});
if (!frame) return null;
if ({scroll}) frame.scrollIntoView({{ block: 'center', inline: 'center', behavior: 'instant' }});
return {PROJECT_RECT}({rect}, null, frame);
"#
        );
        let (wire, _) = evaluate_locator_action_with_deadline(
            EvaluationKind::EngineRead,
            page,
            &owner.to_string(),
            0,
            &body,
            deadline,
        )
        .await?;
        *rect = decode_runtime_serialized_value(serde_json::from_str(&wire)?);
        if rect.is_null() {
            return Err(RwError::Message(
                "Element is not attached to the DOM".into(),
            ));
        }
    }
    Ok(state.to_string())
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

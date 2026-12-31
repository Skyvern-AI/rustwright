use super::*;

pub(crate) const PREVIEW: &str = r#"  const preview = node => {
    const trim = (value, limit) => Array.from(value).length > limit
      ? Array.from(value).slice(0, limit - 1).join('') + '…' : value;
    const line = s => s.replace(/\n/g, '↵').replace(/\t/g, '⇆');
    if (node.nodeType === 3) return line('#text=' + trim(node.nodeValue, 50));
    const tag = node.localName;
    const attrs = Array.from(node.attributes).filter(a => a.name !== 'style' &&
      !(a.name === 'value' && node.type === 'password')).map(({name, value}) =>
      !value && /^(checked|selected|disabled|readonly|multiple|required|autofocus|hidden|open)$/.test(name)
        ? ' ' + name : ' ' + name + '="' + value + '"').sort((a,b) => a.length - b.length);
    const start = '<' + tag + trim(attrs.join(''), 500);
    if (/^(area|base|br|col|embed|hr|img|input|link|meta|param|source|track|wbr)$/.test(tag))
      return line(start + '/>');
    const children = node.childNodes;
    const text = children.length <= 5 && Array.from(children).every(n => n.nodeType === 3)
      ? trim(node.textContent, 50) : '…';
    return line(start + '>' + text + '</' + tag + '>');
  };
"#;

// The receiver is the utility world's private codec. Only CDP has its object id.
const INSTALL: &str = r#"
this.pointer ??= (() => {
  const pins = new Map();
  const add = EventTarget.prototype.addEventListener;
  let history = new WeakMap(), entries = 0;
  const installed = new WeakSet();
  const up = node => node.assignedSlot || node.parentElement || node.getRootNode().host;
__PREVIEW__  function blocker(target, x, y) {
    const roots = [];
    for (let n = target; n;) {
      const root = n.getRootNode();
      if (!root.elementsFromPoint) return preview(document.documentElement);
      roots.unshift(root);
      n = root.host;
    }
    let hit;
    for (let i = 0; i < roots.length; ++i) {
      const root = roots[i], stack = root.elementsFromPoint(x,y), single = root.elementFromPoint(x,y);
      hit = stack[0];
      if (single && ((up(single) === hit && getComputedStyle(single).display === 'contents') ||
          (stack[1] === single && roots.some(r => r.host === hit)))) hit = single;
      if (!hit || roots[i+1]?.host !== hit) break;
    }
    const path = [];
    for (let n = hit; n; n = up(n)) {
      if (n === target) return null;
      path.push(n);
    }
    let why = preview(hit || target.ownerDocument.documentElement);
    for (let n = target; n; n = up(n)) {
      const common = path.indexOf(n);
      if (common < 0) continue;
      if (common > 1) why += ' from ' + preview(path[common - 1]) + ' subtree';
      break;
    }
    return why;
  }
  const events = {
    mouse: ['pointerdown','mousedown','pointerup','mouseup','click','auxclick','dblclick','contextmenu'],
    hover: ['mousemove'],
    tap: ['pointerdown','pointerup','touchstart','touchend','touchcancel']
  };
  let active;
  function capture(event) {
    const a = active;
    if (!a || !event.isTrusted || !events[a.kind].includes(event.type)) return;
    // Chrome delivers click in the pointerup task. A protocol read that sees
    // the last pointerup also sees the click handler and its default action.
    if (a.kind === 'hover' || (a.kind === 'mouse' && event.type === 'pointerup') ||
        event.type === 'touchend' || event.type === 'touchcancel') --a.remaining;
    if (a.kind === 'hover' && a.remaining > 0) {
      if (a.trial) {
        event.preventDefault();
        event.stopImmediatePropagation();
      }
      return;
    }
    const p = event.touches ? event.touches[0] : event;
    if (a.verdict === undefined && p)
      a.verdict = a.target.isConnected ? blocker(a.target, p.clientX, p.clientY) :
        document.documentElement ? preview(document.documentElement) : '<html>';
    if (a.verdict || a.trial) {
      event.preventDefault();
      event.stopPropagation();
      event.stopImmediatePropagation();
    }
  }
  const allEvents = new Set(Object.values(events).flat());
  function install() {
    for (const name of allEvents) add.call(window, name, capture, {capture:true,passive:false});
    if (document.documentElement) installed.add(document.documentElement);
  }
  // document.open() clears window listeners between a move and its press.
  const roots = new MutationObserver(() => {
    if (active && !installed.has(document.documentElement)) install();
  });
  function disarm(pin) {
    if (pin?.arm && active === pin.arm) {
      roots.disconnect();
      active = undefined;
    }
    if (pin) pin.arm = undefined;
  }
  function arm(pin, target, o) {
    if (!installed.has(document.documentElement)) install();
    roots.observe(document, {childList:true});
    const remaining = o.kind === 'hover' ? o.steps : o.kind === 'tap' ? 1 : o.count ?? 1;
    active = pin.arm = {target, kind:o.kind, remaining, trial:o.trial};
  }
  function release(id) {
    const pin = pins.get(id);
    disarm(pin);
    pins.delete(id);
  }
  function observe(id, final) {
    const pin = pins.get(id);
    if (!pin) return {lost:true};
    const a = pin.arm;
    if (!final && a?.remaining > 0) return {pending:true};
    disarm(pin);
    if (a?.verdict) return {blocked:a.verdict};
    pins.delete(id);
    if (!pin.verify) return {done:true};
    const el = pin.node.nodeType === 1 ? pin.node : pin.node.parentElement;
    if (!el || !pin.node.isConnected || pin.node.ownerDocument !== document) return {done:true,detached:true};
    const state = pin.helpers(document).checkInfo(el);
    return state.valid ? {done:true,checked:state.checked} : {done:true,invalid:true};
  }
  const sameBox = (a,b) => a.left === b.left && a.top === b.top &&
    a.width === b.width && a.height === b.height;
  const frameMetadata = new Set(['offset','computedOffset','easing','composite']);
  const paintOnly = /^(.*color|background.*|boxshadow|textshadow|opacity|visibility|outline.*|fill|stroke|textdecoration.*|filter|backdropfilter|cursor)$/;
  const localMotion = /^(transform|translate|rotate|scale|offset.*|cssoffset|perspective)$/;
  function movesTarget(animation, el) {
    try {
      if (animation.playState !== 'running' && !animation.pending) return false;
      const effect = animation.effect, target = effect?.target;
      if (!target) return true;
      const transition = animation.transitionProperty;
      const properties = transition ? [transition] : effect.getKeyframes().flatMap(frame =>
        Object.keys(frame).filter(key => !frameMetadata.has(key)));
      if (!properties.length) return true;
      let local = false;
      for (const name of properties) {
        if (name.startsWith('--')) return true;
        // Transitions use CSS names and keyframes use JavaScript names.
        const property = name.replaceAll('-', '').toLowerCase();
        if (paintOnly.test(property)) continue;
        if (!localMotion.test(property)) return true;
        local = true;
      }
      if (local) {
        for (let n = el; n; n = up(n)) if (n === target) return true;
      }
      return false;
    } catch {
      return true;
    }
  }
  function inlineGeometry(el, style) {
    if (!el.hasAttribute('style')) return false;
    const declarations = el.style;
    let inset = false;
    for (let i = 0; i < declarations.length; ++i) {
      const name = declarations[i];
      if (/^(left|top|right|bottom|inset.*)$/.test(name)) inset = true;
      if (/^(transform|translate|rotate|scale|offset.*)$/.test(name) &&
          declarations.getPropertyValue(name) !== 'none') return true;
    }
    return inset && (style || getComputedStyle(el)).position !== 'static';
  }
  function remember(node, box, now) {
    if (!history.has(node) && ++entries > 32) {
      history = new WeakMap();
      entries = 1;
    }
    history.set(node, {box, since:now});
  }
  function stable(node, initial, start) {
    return new Promise(resolve => {
      let frame, samples = 0;
      const finish = (box, equal) => {
        clearTimeout(timer);
        cancelAnimationFrame(frame);
        if (!equal) remember(node, box, performance.now());
        resolve(equal);
      };
      const sample = () => {
        const box = node.getBoundingClientRect();
        if (!sameBox(initial, box)) return finish(box, false);
        if (++samples >= 2 && performance.now() - start >= 20) return finish(box, true);
        frame = requestAnimationFrame(sample);
      };
      const timer = setTimeout(() => {
        const box = node.getBoundingClientRect();
        finish(box, sameBox(initial, box));
      }, 300);
      frame = requestAnimationFrame(sample);
    });
  }
  const range = document.createRange();
  function fragments(node, css) {
    if (node.nodeType === 3) {
      range.selectNode(node);
      const boxes = Array.from(range.getClientRects());
      range.setStart(document, 0);
      range.collapse(true);
      return boxes;
    }
    if (node.nodeType !== 1) return [];
    if ((css || getComputedStyle(node)).display !== 'contents') return Array.from(node.getClientRects());
    return Array.from(node.childNodes).flatMap(child => fragments(child));
  }
  function center(boxes) {
    if (boxes.length > 1)
      boxes.sort((a,b) => (a.width*a.height < 1.01) - (b.width*b.height < 1.01));
    for (const b of boxes) {
      const x = Math.max(0,b.left), y = Math.max(0,b.top);
      const r = Math.min(innerWidth,b.right), bottom = Math.min(innerHeight,b.bottom);
      if (r > x && bottom > y && (r-x)*(bottom-y) > .99) return [(r+x)/2,(bottom+y)/2];
    }
  }
  const transformed = style => style.transform !== 'none' || style.rotate !== 'none' ||
    style.scale !== 'none' || style.perspective !== 'none';
  async function prepare(id, o, helpers, handle) {
    const rules = helpers(document);
    const now = performance.now();
    let pin = pins.get(id);
    if (!pin && !handle && !o.spec) return {status:'detached'};
    if (!pin) {
      const matches = handle ? [handle] : rules.all(o.spec);
      if (!matches.length) return {status:'missing'};
      if (o.strict && matches.length > 1)
        return {status:'strict',count:matches.length,previews:matches.slice(0,10).map(preview)};
      // Dropped clients may leave a pin behind. Sweep it on the next action.
      for (const [key, other] of pins) if (other.expires < now) release(key);
      pin = {node:matches[0], helpers, logged:!!handle && !o.adopted};
      pins.set(id, pin);
    }
    pin.expires = now + Math.max(120000, o.lease || 0);
    const done = (status, extra) => {
      if (!pin.logged && !['done','quads','scroll'].includes(status) &&
          (pin.node.nodeType === 1 || pin.node.nodeType === 3)) {
        pin.logged = true;
        return {status,preview:preview(pin.node),...extra};
      }
      return {status,...extra};
    };
    const node = pin.node, el = node.nodeType === 1 ? node : node.parentElement;
    if (!el || !node.isConnected || node.ownerDocument !== document) return done('detached');
    let control = rules.stateTarget(el);
    if (o.checked != null && !o.resume) {
      const state = rules.checkInfo(control, false);
      if (!state.valid) return done('invalid');
      if (state.checked === o.checked) {
        release(id);
        return done('done');
      }
      if (state.native_radio && !o.checked) return done('radio');
      pin.control = control;
      pin.verify = !o.trial;
    }
    if (o.resolveOnly) return done('resolved');
    if (o.resume && pin.control && pin.control !== control) return done('detached');
    const direct = el.matches('input,textarea,select') || el.isContentEditable;
    const target = direct ? el : el.closest('button,a,[role=button],[role=link]') || el;
    if (o.onlyScroll && o.resume) {
      release(id);
      return done('done');
    }
    const style = getComputedStyle(el);
    let boxes, rect;
    const measure = () => {
      boxes = fragments(node, style);
      rect = node === el && style.display !== 'contents' && boxes.length !== 1
        ? el.getBoundingClientRect() : boxes[0];
    };
    measure();
    if (!o.force && !o.resume) {
      const sample = direct ? el : el.closest('button,[role=button],[role=checkbox],[role=radio]') || el;
      const box = sample === node && style.display !== 'contents' ? rect : sample.getBoundingClientRect();
      const measured = performance.now();
      const last = history.get(sample);
      const unchanged = last && sameBox(last.box, box);
      if (!unchanged) remember(sample, box, measured);
      // Sample changed boxes and animations that can move this target.
      // A positioned node can be waiting for its first timer tick before any inline write.
      // A matching box for 20 ms clears only the inline and position hints.
      const moves = a => movesTarget(a, el);
      let moving = (!!last && !unchanged) || document.getAnimations().some(moves);
      if (!moving && el.getRootNode() !== document) moving = el.getAnimations().some(moves);
      if (!moving && !(unchanged && measured - last.since >= 20)) {
        moving = style.position !== 'static' && document.scripts.length > 0;
        for (let n = el; n && !moving; n = up(n)) moving = inlineGeometry(n, n === el ? style : undefined);
      }
      if (moving) {
        const settled = await stable(sample, box, measured);
        if (!node.isConnected || !pins.has(id)) return done('detached');
        if (!settled) return done('stable');
        rules.resetObservation();
        control = rules.stateTarget(el);
        if (o.checked != null && pin.control !== control) return done('detached');
        measure();
      }
    }
    if (!o.force) {
      if (!o.onlyScroll && !rules.visible(el, node === el ? rect : undefined, style)) return done('visible');
      if (!o.onlyScroll && o.kind !== 'hover') {
        if (rules.disabledState(control)) return done('enabled');
        for (let n = control; n; n = up(n)) if (n.inert) return done('inert');
      }
    }
    const align = o.onlyScroll ? null : [null,'end','center','start'][o.align];
    const contents = style.display === 'contents';
    if (o.scroll && align && !o.resume) {
      el.scrollIntoView({block:align,inline:align,behavior:'instant'});
      measure();
    }
    if (!boxes.length) return done('noBox');
    let clipped = rect.left < 0 || rect.top < 0 || rect.right > innerWidth || rect.bottom > innerHeight;
    let complex = el instanceof SVGElement || (style.display === 'inline' && el.childElementCount > 0) || transformed(style);
    for (let n = up(el); n; n = up(n)) {
      const css = getComputedStyle(n);
      complex ||= transformed(css);
      if (!clipped && (css.overflowX !== 'visible' || css.overflowY !== 'visible')) {
        const b = n.getBoundingClientRect(), x = b.left + n.clientLeft, y = b.top + n.clientTop;
        clipped = rect.left < x || rect.top < y || rect.right > x+n.clientWidth || rect.bottom > y+n.clientHeight;
      }
    }
    const opaque = o.localOwner;
    const pos = o.position;
    const offset = pos && [(parseInt(style.borderLeftWidth)||0)+pos.x, (parseInt(style.borderTopWidth)||0)+pos.y];
    const protocol = !o.point && !o.onlyScroll && (opaque || (complex && !pos && !contents && node === el));
    const geometry = protocol ? {opaque, viewport:[innerWidth,innerHeight], offset} : undefined;
    if (o.scroll && !align && !o.resume && (clipped || o.onlyScroll || opaque)) {
      pin.scrollTarget = node;
      if (contents) {
        // Scroll the first rendered fragment, even through nested display:contents.
        const walk = document.createTreeWalker(el, 5);
        for (let n = walk.nextNode(); n; n = walk.nextNode()) {
          if (n.nodeType === 1 && !n.getClientRects().length) continue;
          if (n.nodeType === 3 && !fragments(n).some(b => b.width && b.height)) continue;
          if (n.nodeType === 3) {
            while (n && (n.nodeType !== 1 || !n.getClientRects().length)) n = up(n);
          }
          pin.scrollTarget = n || node;
          break;
        }
      }
      return done('scroll',geometry);
    }
    if (protocol) return done('quads',geometry);
    const local = offset ? [rect.left+offset[0],rect.top+offset[1]] : center(boxes);
    if (!o.point && !local) return done('outside');
    const xy = o.point || local;
    const [x,y] = xy.map(v => Math.trunc(v*100)/100);
    if (!o.force) {
      if (!opaque || local) {
        const reason = blocker(target,...(opaque ? local : [x,y]));
        if (reason) return done('blocked',{reason});
      }
      arm(pin,target,o);
    } else if (!pin.verify) release(id);
    return done('ready',{x,y});
  }
  return {prepare,observe,release,disarm:id=>disarm(pins.get(id)),node:(id,scroll) => scroll ? pins.get(id)?.scrollTarget : pins.get(id)?.node};
})();
"#;

const PREPARE: &str = "function(id,o,k,h){return this.pointer.prepare(id,o,this.locators[k],h)}";
const OBSERVE: &str = "function(id,final){return this.pointer.observe(id,final)}";

fn runtime(spec: &Value) -> (&'static LocatorRuntime, usize) {
    static CACHE: [std::sync::OnceLock<LocatorRuntime>; 2] =
        [const { std::sync::OnceLock::new() }; 2];
    let simple = simple_css_locator_spec(spec);
    let kind = if simple { 5 } else { FULL_LOCATOR_KIND };
    let runtime = CACHE[usize::from(simple)].get_or_init(|| {
        let template = if simple {
            LocatorTemplate {
                kind,
                helpers: vec![
                    LOCATOR_CACHE,
                    SHADOW_PIERCING_QUERY_HELPER,
                    CSS_VISIBLE,
                    aria::rules::ROLES,
                    aria::rules::DISABLED,
                    CSS_LOCATOR,
                ],
            }
        } else {
            full_locator_template(false)
        };
        LocatorRuntime {
            bit: 1 << (kind + 8),
            installer: format!(
                "{}{}",
                template.runtime().installer,
                INSTALL.replace("__PREVIEW__", PREVIEW)
            ),
            declarations: String::new(),
            inline: String::new(),
        }
    });
    (runtime, kind)
}

pub(crate) struct Pin {
    pub page: Arc<PageInner>,
    pub resolution: LocatorSessionResolution,
    world: World,
    codec: String,
    id: String,
    pub page_offset: [f64; 2],
    pub cleanup: bool,
    first: bool,
}

impl Drop for Pin {
    fn drop(&mut self) {
        if !self.cleanup {
            return;
        }
        let client = &self.page.browser.client;
        let command = json!({
            "id":next_private_command_id(&client.next_id),
            "sessionId":self.resolution.session_id,
            "method":"Runtime.callFunctionOn",
            "params":{"objectId":self.codec,"functionDeclaration":"function(id){this.pointer?.release(id)}",
                "arguments":[{"value":self.id}]}
        });
        let _ = client.write_tx.send(CdpOutgoing::Text {
            payload: command.to_string(),
            tracker: None,
            diagnostic_id: None,
        });
    }
}

impl Pin {
    pub async fn resolve(
        page: Arc<PageInner>,
        plan: &ActionPlan,
        deadline: OperationDeadline,
    ) -> RwResult<Self> {
        let target = &plan.target;
        let resolution = resolve_locator_action_session(
            page.clone(),
            target.compiled.wire(target.strict),
            deadline,
        )
        .await?;
        if resolution.chain.missing {
            return Err(RwError::LocatorMissing);
        }
        if target
            .handle
            .as_ref()
            .and_then(|node| node["__rustwright_frame_id"].as_str())
            .is_some_and(|id| id != resolution.frame_id)
        {
            return Err(RwError::FrameDetached);
        }
        let client = &page.browser.client;
        let (world, _) =
            execution_context_for_locator_resolution(&page, &resolution, deadline).await?;
        let codec = world_codec(client, &world, None, None, deadline)
            .await
            .map_err(|e| {
                if is_locator_wait_context_loss(&e) {
                    client.worlds().lock().unwrap().retire(&world);
                }
                e
            })?;
        Ok(Self {
            page,
            resolution,
            world,
            codec,
            id: new_action_dispatch_token()?,
            page_offset: [0., 0.],
            cleanup: false,
            first: true,
        })
    }

    pub(crate) async fn node(&self, deadline: OperationDeadline) -> RwResult<Value> {
        self.check_documents()?;
        let id = self
            .call(
                "function(id){return this.pointer.node(id)}",
                None,
                json!([{"value":self.id}]),
                false,
                deadline,
            )
            .await?;
        if !id.is_string() {
            return Err(RwError::LocatorMissing);
        }
        Ok(
            json!({"objectId":id,"subtype":"node","__rustwright_session_id":self.resolution.session_id}),
        )
    }

    pub fn check_documents(&self) -> RwResult<()> {
        if self.world.state.lock().unwrap().gone {
            return Err(self.world.end_error());
        }
        self.resolution.check(&self.page)
    }

    async fn call(
        &self,
        source: &str,
        runtime: Option<&LocatorRuntime>,
        args: Value,
        by_value: bool,
        deadline: OperationDeadline,
    ) -> RwResult<Value> {
        let client = &self.page.browser.client;
        let result = send_serialized_evaluate(
            client,
            &self.world,
            &self.codec,
            source,
            runtime,
            deadline,
            args,
            by_value,
            runtime.is_some(),
            None,
            None,
        )
        .await;
        let (mut reply, _) = result.map_err(|e| {
            if rejected_call(&e) == Some(RejectedCall::MissingObject) {
                self.world.forget(&self.codec);
                RwError::EvaluationNotDispatched
            } else if is_protocol_context_loss(&e) {
                client.worlds().lock().unwrap().retire(&self.world);
                RwError::ExecutionContextDestroyed
            } else {
                e
            }
        })?;
        check_evaluation_reply(
            client,
            &self.resolution.session_id,
            &reply,
            ExceptionStack::Raw,
        )?;
        Ok(reply["result"][if by_value { "value" } else { "objectId" }].take())
    }

    async fn preview_blocker(&self, hit: &Value, deadline: OperationDeadline) -> RwResult<String> {
        let client = &self.page.browser.client;
        let session = &self.resolution.session_id;
        let frame = hit["frameId"].as_str().ok_or(RwError::LocatorMissing)?;
        let route = self
            .page
            .resolve_frame(Some(frame), deadline, false)
            .await?;
        if route.session_id != *session {
            return Err(RwError::FrameOwnershipChanged);
        }
        let (_, ctx) =
            execution_context_for_locator_resolution(&self.page, &route, deadline).await?;
        let mut temp = TemporaryObjects::new(client, session);
        let node = client.send("DOM.resolveNode", json!({
            "backendNodeId":hit["backendNodeId"], "executionContextId":ctx, "objectGroup":temp.group()
        }), Some(session), deadline.remaining()?).await?;
        route.check(&self.page)?;
        let reply = client
            .send(
                "Runtime.callFunctionOn",
                json!({
                    "objectId":node["object"]["objectId"], "returnByValue":true,
                    "functionDeclaration":format!("function(){{{PREVIEW}return preview(this)}}")
                }),
                Some(session),
                deadline.remaining()?,
            )
            .await?;
        Ok(
            check_evaluation_reply(client, session, &reply, ExceptionStack::Raw)?["value"]
                .as_str()
                .unwrap_or("iframe")
                .into(),
        )
    }

    async fn disarm(&self, deadline: OperationDeadline) -> RwResult<()> {
        self.call(
            "function(id){this.pointer.disarm(id)}",
            None,
            json!([{"value":self.id}]),
            true,
            deadline,
        )
        .await?;
        Ok(())
    }

    pub async fn observe(&self, final_read: bool, deadline: OperationDeadline) -> RwResult<Value> {
        self.call(
            OBSERVE,
            None,
            json!([{"value":self.id},{"value":final_read}]),
            true,
            deadline,
        )
        .await
    }

    pub async fn prepare(
        &mut self,
        plan: &ActionPlan,
        attempt: usize,
        deadline: OperationDeadline,
    ) -> RwResult<Value> {
        let client = &self.page.browser.client;
        let session = &self.resolution.session_id;
        let mut temp = TemporaryObjects::new(client, session);
        let spec = selector::lowered(&self.resolution.locator_json)?;
        let (runtime, kind) = runtime(&spec);
        let o = &plan.options;
        let layout = self
            .resolution
            .owner_layout(&self.page, o.scroll.is_none(), deadline)
            .await?;
        self.page_offset = [layout.page_x, layout.page_y];
        if layout.hidden && !o.force {
            return Ok(json!({"status":"frame"}));
        }
        let options = || {
            json!({
                "onlyScroll":matches!(plan.operation,Operation::ScrollIntoView), "steps":o.steps.unwrap_or(1).max(1),
                "count":o.click_count.unwrap_or(1).max(0), "localOwner":self.resolution.has_local_owner(),
                "align":attempt % 4, "scroll":o.scroll.is_none(), "force":o.force, "trial":o.trial,
                "kind":match plan.operation { Operation::Hover => "hover", Operation::Tap => "tap", _ => "mouse" },
                "checked":match plan.operation { Operation::SetChecked(v) => Some(v), _ => None },
                "position":o.position, "strict":plan.target.strict
            })
        };
        let mut data = options();
        if o.delay > 0.0 {
            data["lease"] = json!(o.delay * 2.0 * o.click_count.unwrap_or(1) as f64 + 120_000.0);
        }
        let mut handle = None;
        if self.first {
            if let Some(node) = &plan.target.handle {
                handle = Some(adopt(&mut temp, &self.world, node, deadline).await?);
            } else {
                let engine = if plan.target.compiled.spec()["kind"] == "frame" {
                    selector::engine_world(&spec)
                } else {
                    plan.target.compiled.engine_world()
                };
                if engine == Some(WorldKind::Main) {
                    let nodes = adopt_matches(
                        &self.page,
                        &self.resolution,
                        &self.world,
                        &mut temp,
                        (!plan.target.strict).then_some(0),
                        deadline,
                    )
                    .await
                    .map_err(|e| match e {
                        RwError::Message(s) if s.starts_with("Unable to adopt") => {
                            RwError::LocatorMissing
                        }
                        other => other,
                    })?;
                    if nodes.is_empty() {
                        return Ok(json!({"status":"missing"}));
                    }
                    if plan.target.strict && nodes.len() > 1 {
                        let count = nodes.len();
                        let args = Value::Array(nodes.into_iter().take(10).collect());
                        let source =
                            format!("function(){{{PREVIEW}return Array.from(arguments,preview)}}");
                        let previews = self.call(&source, None, args, true, deadline).await?;
                        return Ok(json!({"status":"strict","count":count,"previews":previews}));
                    }
                    data["adopted"] = true.into();
                    handle = nodes.into_iter().next();
                } else {
                    data["spec"] = (*spec).clone();
                }
                if !o.force
                    && self.page.handlers.enabled()
                    && !delivery::nested(self.page.handlers.running())
                {
                    data["resolveOnly"] = Value::Bool(true);
                }
            }
        }
        // A remote browser may need several healthy exchanges to prepare a single pin.
        let exchange = || -> RwResult<OperationDeadline> {
            if plan.timeout == DISABLED_ACTION_TIMEOUT {
                Ok(OperationDeadline::new(
                    deadline.remaining_capped(Duration::from_secs(1))?,
                ))
            } else {
                Ok(deadline)
            }
        };
        let mut object = None;
        let mut scroll: Option<QueuedCdpCommand> = None;
        let mut parent_hit: Option<QueuedCdpCommand> = None;
        loop {
            self.check_documents()?;
            self.cleanup = true;
            let mut args = json!([{"value":self.id},{},{"value":kind},{"value":null}]);
            args[1]["value"] = data;
            if let Some(handle) = handle.take() {
                args[3] = handle;
            }
            let (reply, scrolled, hit) = tokio::join!(
                self.call(PREPARE, Some(runtime), args, true, exchange()?),
                wait_queued(scroll.take()),
                wait_queued(parent_hit.take())
            );
            if let Some(status) = scroll_status(scrolled)? {
                // A queued remeasurement may have armed a target after a failed scroll.
                if reply.as_ref().is_ok_and(|r| r["status"] == "ready") {
                    self.disarm(exchange()?).await?;
                }
                return Ok(json!({"status":status}));
            }
            let mut reply = reply?;
            self.first = false;
            let status = reply["status"].as_str().unwrap_or_default();
            if !matches!(status, "scroll" | "quads") {
                self.cleanup = !matches!(status, "done" | "missing" | "strict")
                    && !(status == "ready"
                        && o.force
                        && (!matches!(plan.operation, Operation::SetChecked(_)) || o.trial));
                if status == "ready" {
                    let hit = match hit {
                        Err(RwError::Cdp { message, .. })
                            if message.contains("No node found at given location") =>
                        {
                            self.disarm(exchange()?).await?;
                            return Ok(json!({"status":"outside"}));
                        }
                        result => result?,
                    };
                    if let Some(hit) = hit {
                        if hit["frameId"].as_str() != Some(self.resolution.frame_id.as_str()) {
                            self.disarm(exchange()?).await?;
                            let reason = self.preview_blocker(&hit, exchange()?).await?;
                            reply["status"] = json!("blocked");
                            reply["reason"] = Value::String(reason);
                        }
                    }
                }
                return Ok(reply);
            }
            if object.is_none() {
                let remote = self
                    .call(
                        "function(id,scroll){return this.pointer.node(id,scroll)}",
                        None,
                        json!([{"value":self.id},{"value":status=="scroll"}]),
                        false,
                        exchange()?,
                    )
                    .await?;
                temp.one_off = Some(remote.as_str().ok_or(RwError::LocatorMissing)?.into());
                object = Some(remote);
            }
            data = options();
            data["resume"] = json!(true);
            if status == "scroll" {
                let mut params = json!({"objectId":object});
                if let Some(position) = &o.position {
                    params["rect"] =
                        json!({"x":position["x"],"y":position["y"],"width":0,"height":0});
                }
                self.check_documents()?;
                scroll = Some(client.enqueue(
                    "DOM.scrollIntoViewIfNeeded",
                    params,
                    Some(session),
                    exchange()?.remaining()?,
                )?);
            }
            if !reply["viewport"].is_array() {
                continue;
            }
            // Scroll, measurement and viewport query run in order on this session.
            let opaque = reply["opaque"] == true;
            let positioned = reply["offset"].is_array();
            let method = if positioned {
                "DOM.getBoxModel"
            } else {
                "DOM.getContentQuads"
            };
            let measure = client.enqueue(
                method,
                json!({"objectId":object}),
                Some(session),
                exchange()?.remaining()?,
            )?;
            let viewport = if opaque && !positioned {
                Some(client.enqueue(
                    "Page.getLayoutMetrics",
                    json!({}),
                    Some(session),
                    exchange()?.remaining()?,
                )?)
            } else {
                None
            };
            let (scrolled, model, metrics) = tokio::join!(
                wait_queued(scroll.take()),
                measure.wait(),
                wait_queued(viewport)
            );
            if let Some(status) = scroll_status(scrolled)? {
                return Ok(json!({"status":status}));
            }
            let model = model?;
            let point = if positioned {
                geometry::offset_point(
                    &model["model"],
                    serde_json::from_value(reply["offset"].take())?,
                )?
            } else {
                let viewport = if let Some(metrics) = metrics? {
                    let size = &metrics["cssLayoutViewport"];
                    [
                        size["clientWidth"]
                            .as_f64()
                            .ok_or(RwError::LocatorMissing)?,
                        size["clientHeight"]
                            .as_f64()
                            .ok_or(RwError::LocatorMissing)?,
                    ]
                } else {
                    serde_json::from_value(reply["viewport"].take())?
                };
                geometry::point(&model["quads"], viewport)?
            };
            let Some(point) = point else {
                return Ok(
                    json!({"status":if positioned || model["quads"].as_array().is_some_and(Vec::is_empty) {"noBox"} else {"outside"}}),
                );
            };
            if opaque && !o.force {
                // A hit in an ancestor document means an owner was covered. Keep the
                // local interceptor for hits within the selected document.
                parent_hit = Some(client.enqueue(
                    "DOM.getNodeForLocation",
                    json!({"x":point[0].floor() as i64,"y":point[1].floor() as i64}),
                    Some(session),
                    exchange()?.remaining()?,
                )?);
            }
            data["point"] = json!(point);
        }
    }
}

async fn wait_queued(command: Option<QueuedCdpCommand>) -> RwResult<Option<Value>> {
    match command {
        Some(command) => command.wait().await.map(Some),
        None => Ok(None),
    }
}

fn scroll_status(result: RwResult<Option<Value>>) -> RwResult<Option<&'static str>> {
    match result {
        Err(RwError::Cdp { message, .. })
            if message.contains("Node does not have a layout object") =>
        {
            Ok(Some("noBox"))
        }
        Err(RwError::Cdp { message, .. }) if message.contains("Node is detached") => {
            Ok(Some("detached"))
        }
        Err(error) => Err(error),
        Ok(_) => Ok(None),
    }
}

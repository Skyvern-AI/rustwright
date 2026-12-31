// The factory outlives individual queries. Keep only weak identities between reads.
pub(crate) const IDENTITIES: &str = "const ariaRefs=new WeakMap(),agentMarks=[];let lastRef=0;";

pub(crate) const SNAPSHOT: &str = r#"
  // Keep unmatched UTF-16 units distinct from both real Unicode and literal backslashes.
  const wireText = s => s.replace(/[\ue000\ud800-\udfff]/gu, c => '\ue000' + c.charCodeAt(0).toString(16));
  const protectStrings = (doc, options) => {
    if (!options) return wireText;
    const secrets = [];
    if (options.maskPasswordValues) {
      // An echo can precede the password control, or live in a different open shadow root.
      for (const input of queryTrees(doc, 'input[type=password i]', {})) {
        for (const value of [input.value, attrOf(input, 'value')]) {
          if (!value) continue;
          for (const form of [value, flat(value), normalize(value)])
            if (form && !secrets.includes(form)) secrets.push(form);
        }
      }
      secrets.sort((a, b) => b.length - a.length);
    }
    const redact = value => {
      for (const secret of secrets) value = value.replaceAll(secret, '••••••');
      return value;
    };
    // A visible echo may cross inline elements. Scrub that run before it
    // leaves the world, without changing the boundaries of unrelated text.
    if (secrets.length) options.scrubRuns = rows => {
      for (let i = 0; i < rows.length;) {
        if (typeof rows[i] !== 'string') { ++i; continue; }
        const first = i;
        let run = '';
        while (typeof rows[i] === 'string' || rows[i] === 1) {
          run += rows[i] === 1 ? ' ' : rows[i];
          ++i;
        }
        const normalized = normalize(run), masked = redact(normalized);
        if (masked !== normalized) {
          rows[first] = masked;
          rows.fill('', first + 1, i);
        }
      }
    };
    let remaining = (options.maxChars ?? Infinity) * 2;
    return value => {
      value = redact(value);
      if (value.length > options.maxChars || (remaining -= value.length) < 0) {
        options.truncated = true;
        return '';
      }
      return wireText(value);
    };
  };
  // Test only string candidates. Each token owns two slots, the second for a URL.
  // Text runs use the first token's slot, including an initial block boundary.
  const regexPairs = (rows, sources, result) => {
    const patterns = sources.map((source, i) => {
      try { return new RegExp(source); } catch (e) {
        (result.invalid ??= []).push([i, e.message]);
        return null;
      }
    });
    const hits = [];
    const probe = (slot, value) => {
      if (!value) return;
      value = value.replace(/\ue000([0-9a-f]{4})/g, (_, code) => String.fromCharCode(parseInt(code, 16)));
      for (let i = 0; i < patterns.length; ++i)
        if (patterns[i]?.test(value)) hits.push([i, slot]);
    };
    // Empty generics disappear before Rust joins adjacent strings.
    const stack = [], ignored = Object.create(null);
    let lastContent = -1;
    for (let i = 0; i < rows.length; ++i) {
      const t = rows[i];
      if (typeof t === 'string') {
        if (normalize(t)) lastContent = i;
      } else if (t === 0) {
        const start = stack.pop();
        if (rows[start][0] === 'generic' && lastContent < start) ignored[start] = i;
        else lastContent = i;
      } else if (t !== 1) stack.push(i);
    }
    let run = '', first = -1;
    for (let i = 0; i <= rows.length; ++i) {
      if (ignored[i]) { i = ignored[i]; continue; }
      const t = rows[i];
      if (typeof t === 'string' || t === 1) {
        if (first < 0) first = i;
        run += t === 1 ? ' ' : t;
        continue;
      }
      if (first >= 0) {
        probe(first * 2, normalize(run));
        first = -1;
        run = '';
      }
      if (t && typeof t[1] === 'string') probe(i * 2, t[1]);
      if (t && t[0] === 'link' && t[t.length - 2] === 8) probe(i * 2 + 1, t[t.length - 1]);
    }
    return hits;
  };
  const ariaSnapshot = (root, ai, boxes, agent, sources) => {
    if (agent) return agent((el, options) => {
      snapshotOptions = options;
      try { return ariaSnapshot(el, false, false); }
      finally { snapshotOptions = undefined; }
    }, agentMarks);
    if (!root || typeOf(root) !== 1) throw new Error('Can only capture aria snapshot of Element nodes.');
    const rows = [], seen = new WeakSet(), doc = ownerDoc(root);
    const safe = protectStrings(doc, snapshotOptions);
    const readName = node => safe(nameInfo(node, false, true).text);
    if (snapshotOptions?.fingerprint) {
      // A reconnected agent has a new holder. Adopt only the exact marker it found.
      const mark = snapshotOptions.restore;
      if (mark) {
        if (attrOf(root, mark.attr) !== mark.marker) return null;
        agentMarks.push({...mark, weak:new WeakRef(root)});
      }
      const frame = ['IFRAME','FRAME'].includes(nameOf(root));
      const role = frame ? 'iframe' : locatorRoleOf(root);
      const name = frame ? '' : readName(root);
      if (snapshotOptions.truncated || !role || tables().presentation(role)) return null;
      return {role, name};
    }
    const text = value => { if (value) rows.push(safe(value)); };
    const stateKeys = Object.keys(states);
    const pending = [{children:[root].values()}];
    let depth = 0;
    while (pending.length) {
      const parent = pending[pending.length - 1];
      const {value:node, done} = snapshotOptions?.truncated ? {done:true} : parent.children.next();
      if (done) {
        pending.pop();
        if (!parent.exit) break;
        if (!snapshotOptions?.truncated) {
          text(cssContent(parent.exit, '::after'));
          const target = parent.semantic;
          if (target?.role === 'link' && hasAttr(parent.exit, 'href')) {
            let href = attrOf(parent.exit, 'href');
            const comma = href.startsWith('data:') ? href.indexOf(',') : -1;
            if (comma >= 0) href = href.slice(0, comma + 1) + '…';
            target.url = safe(href);
          }
          if (target?.role === 'textbox' && hasAttr(parent.exit, 'placeholder')) {
            const hint = safe(attrOf(parent.exit, 'placeholder'));
            if (hint !== target.name) target.placeholder = hint;
          }
        }
        if (parent.block) rows.push(1);
        if (parent.row) {
          --depth;
          if (snapshotOptions?.truncated && !snapshotOptions.refsFull && !parent.completeChild) {
            rows.length = parent.start;
            snapshotOptions.entries.pop();
          } else {
            if (parent.url !== undefined) parent.row.push(8, parent.url);
            if (parent.placeholder !== undefined) parent.row.push(9, parent.placeholder);
            parent.completeChild = true;
            rows.push(0);
          }
        }
        if (parent.completeChild) pending[pending.length - 1].completeChild = true;
        continue;
      }
      if (seen.has(node)) continue;
      seen.add(node);
      if (typeOf(node) === 3) {
        if (parent.show && parent.semantic?.role !== 'textbox' && renderedText(node)) text(node.nodeValue);
        continue;
      }
      if (typeOf(node) !== 1) continue;
      const exposed = !isHiddenForAria(node);
      if (!ai && !exposed) continue;
      const show = exposed || visible(node);
      const tag = nameOf(node), style = ariaStyle(node);
      const frame = tag === 'IFRAME' || tag === 'FRAME';
      let role = show && (frame ? 'iframe' : locatorRoleOf(node) || (ai ? 'generic' : ''));
      if (tables().presentation(role)) role = '';
      const only = first(node);
      if (!snapshotOptions && role === 'generic' && only && typeOf(only) === 3 && !next(only) &&
          (style.display === 'inline' || (style.display === 'contents' && textBox(only)))) role = '';
      if (snapshotOptions && role && depth > snapshotOptions.maxDepth) continue;
      const block = !role && ((style.display || 'inline') !== 'inline' || tag === 'BR');
      const entry = {exit:node, block, show, role, start:rows.length, children:composedChildren(node, false, doc)};
      entry.semantic = role ? entry : parent.semantic;
      if (role) {
        if (snapshotOptions && snapshotOptions.entries.length >= snapshotOptions.maxRefs) {
          snapshotOptions.refsFull = snapshotOptions.truncated = true;
          continue;
        }
        ++depth;
        const name = frame ? '' : readName(node);
        const row = name ? [role, name] : [role];
        for (let i = 0; i < stateKeys.length; ++i) {
          const key = stateKeys[i];
          if (!supportsState(key, role)) continue;
          const value = states[key](node);
          if (value === false || value === 0) row.push(-1 - i);
          else if (value !== undefined) row.push(i, value === true ? 1 : value);
        }
        if (ariaValue(node, 'hidden') === 'true') row.push(12);
        if (snapshotOptions) snapshotOptions.track(node, row);
        if (ai && (frame || style.pointerEvents !== 'none') && visible(node)) {
          let prior = ariaRefs.get(node);
          if (!prior || prior.role !== role || prior.name !== name) {
            prior = {role, name, id: ++lastRef};
            ariaRefs.set(node, prior);
          }
          row.push(10, prior.id);
        }
        if (boxes) {
          const r = element.getBoundingClientRect.call(node);
          row.push(11, r.x, r.y, r.width, r.height);
        }
        entry.row = row;
        entry.name = name;
        rows.push(row);
        if ((node instanceof HTMLInputElement || node instanceof HTMLTextAreaElement) && !['checkbox','radio','file'].includes(node.type)) {
          const value = controlValue(node);
          if (value) {
            text(value);
            if (style.display !== 'inline') rows.push(1);
          }
        } else if (snapshotOptions && role === 'slider') text(controlValue(node, true));
      }
      pending.push(entry);
      if (block) rows.push(1);
      text(cssContent(node, '::before'));
    }
    snapshotOptions?.scrubRuns?.(rows);
    const wire = JSON.stringify(rows);
    if (!sources) return wire;
    const result = {wire, hits:[]};
    if (sources.length) result.hits = regexPairs(rows, sources, result);
    return result;
  };
"#;

// The opt-in agent keeps its own reference ranges. Cleanup touches only elements
// tagged by this holder, including those in shadow trees and detached subtrees.
#[cfg(feature = "python")]
pub(crate) const AGENT: &str = r#"
({attr, generation, startAt, maxRefs, maxChars, maskPasswordValues, maxDepth, keep}) => (read, marks) => {
  const session = generation.slice(0, generation.lastIndexOf(':g'));
  const retained = Object.create(null);
  for (const ref of keep || []) retained[ref] = true;
  let length = 0;
  for (const mark of marks) {
    const node = mark.weak.deref();
    if (!node || Element.prototype.getAttribute.call(node, mark.attr) !== mark.marker) continue;
    if (mark.attr !== attr || mark.session !== session || (keep && (mark.generation !== generation || retained[mark.ref])))
      marks[length++] = mark;
    else Element.prototype.removeAttribute.call(node, attr);
  }
  marks.length = length;
  if (keep) return;
  const entries = [];
  const options = {
    maskPasswordValues, remaining: 5000, maxDepth, maxChars, maxRefs, entries, truncated: false,
    track(node, row) {
      const id = startAt + entries.length + 1;
      row.push(10, id);
      entries.push(node);
    }
  };
  const wire = read(document.body || document.documentElement, options);
  try {
    for (let i = 0; i < entries.length; ++i) {
      const ref = 'e' + (startAt + i + 1), marker = generation + ':' + ref;
      marks.push({weak:new WeakRef(entries[i]), marker, ref, session, generation, attr});
      Element.prototype.setAttribute.call(entries[i], attr, marker);
    }
  } catch (error) {
    for (const mark of marks.splice(length)) {
      const node = mark.weak.deref();
      if (node && Element.prototype.getAttribute.call(node, attr) === mark.marker)
        Element.prototype.removeAttribute.call(node, attr);
    }
    throw error;
  }
  return {wire, partial: options.truncated};
}
"#;

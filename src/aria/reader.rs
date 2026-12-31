// The factory outlives individual queries. Keep only weak identities between reads.
pub(crate) const IDENTITIES: &str =
    "const ariaRefs=new WeakMap(),agentMarks=[];let lastRef=0,lastAria=Object.create(null);";

pub(crate) const SNAPSHOT: &str = r#"
  // Keep unmatched UTF-16 units distinct from both real Unicode and literal backslashes.
  const wireText = s => s.replace(/[\ue000\ud800-\udfff]/gu, c => '\ue000' + c.charCodeAt(0).toString(16));
  // Bound the inner JSON before stringify. The outer CDP string can double
  // escapes, still leaving room in the 256 MiB message for its envelope.
  const snapshotBudget = () => {
    let remaining = 64 * 1024 * 1024 - 128;
    const take = n => {
      if ((remaining -= n) < 0) throw new Error('Accessibility snapshot exceeds the 64 MiB size limit');
    };
    const string = s => {
      take(3 + s.length);
      if (/[^\x20-\x7e]|["\\]/.test(s)) for (let i = 0; i < s.length; i++) {
        const c = s.charCodeAt(i);
        if (c < 32) take(5);
        else if (c === 34 || c === 92 || (c > 127 && c < 2048)) take(1);
        else if (c >= 2048) take(2);
      }
    };
    return {take,string};
  };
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
      for (const secret of secrets) {
        if (value === secret) return '••••••';
        if (secret.length >= 4) value = value.replaceAll(secret, '••••••');
      }
      return value;
    };
    if (options.entries) {
      options.title = redact(doc.title || '').slice(0, options.maxChars);
      options.url = redact(doc.URL || '').slice(0, options.maxChars);
    }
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
          if (masked.length > options.maxChars || (remaining -= masked.length - run.length) < 0) {
            options.truncated = true;
            rows[first] = '';
          } else rows[first] = masked;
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
  const lookupAria = key => lastAria[key];
  const ariaSnapshot = (root, ai, boxes, agent, sources, seq, probe) => {
    if (agent) return agent((el, options) => {
      snapshotOptions = options;
      try { return ariaSnapshot(el, false, false); }
      finally { snapshotOptions = undefined; }
    }, agentMarks, {queryTrees,attrOf,flat,normalize,wireText,element,nameOf,locatorRoleOf,tables,protectStrings});
    if (!root || typeOf(root) !== 1) throw new Error('Can only capture aria snapshot of Element nodes.');
    const rows = [], seen = new WeakSet(), doc = ownerDoc(root);
    const protect = snapshotOptions ? snapshotOptions.protect(doc, snapshotOptions) : wireText, budget = snapshotBudget();
    const safe = value => {
      if (!snapshotOptions && value.length > 9000000) {
        let bytes = 0;
        for (const c of value) {
          const code = c.codePointAt(0);
          bytes += code === 0xe000 || (code >= 0xd800 && code <= 0xdfff) ? 7 :
            code < 32 ? 6 : code < 128 ? 1 : code < 2048 ? 2 : code < 65536 ? 3 : 4;
          if (bytes > 64 * 1024 * 1024) budget.take(bytes);
        }
      }
      const s = protect(value);
      budget.string(s);
      return s;
    };
    const readName = node => safe(nameInfo(node, false, true).text);
    if (snapshotOptions?.inspect) return snapshotOptions.inspect(root,doc,readName);
    const text = value => { if (value) rows.push(safe(value)); };
    const byRef = ai ? Object.create(null) : null, ids = ai ? new WeakMap() : null;
    const active = ai && doc.hasFocus?.() ? doc.activeElement : null;
    if (ai) rows.push([14, safe(doc.baseURI || ''), seq || 0]);
    const stateKeys = Object.keys(states);
    const pending = [{children:[root].values()}];
    let depth = 0;
    while (pending.length) {
      budget.take(2);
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
            if (parent.contributors) {
              for (const source of parent.contributors) {
                const id = ids.get(source);
                if (id && source !== parent.exit) {
                  budget.take(16);
                  parent.row.push(17,id);
                }
              }
            }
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
        if (snapshotOptions?.entries && snapshotOptions.entries.length >= snapshotOptions.maxRefs) {
          snapshotOptions.refsFull = snapshotOptions.truncated = true;
          continue;
        }
        ++depth;
        const info = ai && !frame ? nameInfo(node, false, true, true) : null;
        const name = info ? safe(info.text) : frame ? '' : readName(node);
        const row = name ? [role, name] : [role];
        for (let i = 0; i < stateKeys.length; ++i) {
          const key = stateKeys[i];
          if (!supportsState(key, role)) continue;
          const value = states[key](node);
          if (value === false || value === 0) row.push(-1 - i);
          else if (value !== undefined) row.push(i, value === true ? 1 : value);
        }
        if (ariaValue(node, 'hidden') === 'true') row.push(12);
        snapshotOptions?.track?.(node, row);
        if (ai && (frame || style.pointerEvents !== 'none') && visible(node)) {
          let prior = ariaRefs.get(node);
          if (!prior || prior.role !== role || prior.name !== name) {
            prior = {role, name, id: ++lastRef};
            ariaRefs.set(node, prior);
          }
          row.push(10, prior.id);
          if (style.cursor === 'pointer') row.push(15);
          ids.set(node,prior.id);
          byRef[(seq ? 'f' + seq : '') + 'e' + prior.id] = node;
          entry.contributors = info?.elements;
        }
        if (node === active) row.push(16);
        if (boxes) {
          const r = element.getBoundingClientRect.call(node);
          row.push(11, r.x, r.y, r.width, r.height);
        }
        budget.take(role.length + 5 + 4 * row.length + (boxes ? 100 : 0));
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
    if (sources?.length) return probe(rows, sources, budget, normalize);
    const wire = JSON.stringify(rows);
    if (seq !== undefined) lastAria = byRef || Object.create(null);
    return sources ? {wire} : wire;
  };
  ariaSnapshot.lookup = lookupAria;
"#;

#[cfg(any(feature = "python", test))]
pub(crate) const PROBE: &str = r#"
  // Intern candidate strings. Group names by role and applicable states so
  // repeated buttons cost one regex test per distinct name.
  (rows, spec, budget, normalize) => {
    const ids = new Map(), strings = [], groups = new Map(), texts = new Map(), urls = new Map();
    const intern = s => {
      if (!ids.has(s)) { ids.set(s, strings.length); strings.push(s); }
      return ids.get(s);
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
    const wantText = spec.some(([,fields]) => fields & 1);
    let run = '';
    for (let i = 0; i <= rows.length; ++i) {
      if (ignored[i]) { i = ignored[i]; continue; }
      const t = rows[i];
      if (typeof t === 'string' || t === 1) {
        if (wantText) run += t === 1 ? ' ' : t;
        if (t !== 1) { budget.take(8); rows[i] = intern(t) + 2; }
        continue;
      }
      if (run) {
        const s = normalize(run);
        // A lone child equal to its parent's name disappears in the tree.
        if (s && !(t === 0 && stack[stack.length-1] === s)) {
          if (!ids.has(s)) budget.string(s);
          texts.set(intern(s), true);
        }
        run = '';
      }
      if (wantText) {
        if (t === 0) stack.pop();
        else if (t) {
          if (stack.length) stack[stack.length-1] = null;
          stack.push(t[1]);
        }
      }
      if (!t) continue;
      const hasUrl = t[0] === 'link' && t[t.length-2] === 8;
      if (hasUrl) {
        const id = intern(t[t.length-1]);
        budget.take(8);
        t[t.length-1] = id;
        if (strings[id]) urls.set(id,true);
      }
      if (typeof t[1] !== 'string') continue;
      const id = intern(t[1]), states = [];
      for (let j = 2; j < t.length;) {
        const tag = t[j++];
        if (tag >= 8) break;
        if (tag < 0) states[-tag-1] = -tag === 5 ? 0 : false;
        else { const value = t[j++]; states[tag] = tag !== 4 && value === 1 ? true : value; }
      }
      const key = t[0] + JSON.stringify(states);
      if (!groups.has(key)) groups.set(key, {role:t[0],states,ids:new Map()});
      groups.get(key).ids.set(id,true);
      budget.take(12);
      t.splice(1,1,13,id);
    }
    const invalid = [];
    let hits = '';
    for (let i = 0; i < spec.length; ++i) {
      const [source,fields,names] = spec[i], tested = new Map();
      let re, bad = false;
      const probe = candidates => {
        for (const id of candidates.keys()) {
          if (tested.has(id)) continue;
          tested.set(id,true);
          if (!re) {
            try { re = new RegExp(source.replace(/\ue000([0-9a-f]{4})/g, (_, code) => String.fromCharCode(parseInt(code,16)))); }
            catch (err) { budget.take(16); budget.string(err.message); invalid.push([i,err.message]); bad = true; return; }
          }
          const s = strings[id].replace(/\ue000([0-9a-f]{4})/g, (_, code) => String.fromCharCode(parseInt(code,16)));
          if (re.test(s)) {
            const pair = i + ',' + id + ';';
            budget.take(pair.length);
            hits += pair;
          }
        }
      };
      if (fields & 1) probe(texts);
      if (!bad && fields & 2) probe(urls);
      for (const [role,flags] of names) {
        if (bad) break;
        for (const group of groups.values()) {
          if ((role === 'fragment' || role === group.role) && flags.every(([k,v]) => group.states[k] === v))
            probe(group.ids);
          if (bad) break;
        }
      }
    }
    return {wire:JSON.stringify(rows),strings,hits,invalid};
  }
"#;

// The opt-in agent keeps its own reference ranges. Cleanup touches only elements
// tagged by this holder, including those in shadow trees and detached subtrees.
#[cfg(feature = "python")]
pub(crate) const AGENT: &str = r#"
(config, target) => (read, marks, {queryTrees,attrOf,flat,normalize,wireText,element,nameOf,locatorRoleOf,tables,protectStrings}) => {
  const {attr, generation, startAt, maxRefs, maxChars, maskPasswordValues, maxDepth, keep} = config;
  if (config.fingerprint || config.restoreAll) {
    const snapshotOptions = {...config, protect:protectStrings};
    snapshotOptions.inspect = (root,doc,readName) => {
      if (snapshotOptions?.restoreAll) {
        const {attr,session,dirty} = snapshotOptions.restoreAll;
        let epoch = 0;
        const found = [];
        for (const node of queryTrees(doc, '[' + attr + ']', {})) {
          const marker = attrOf(node,attr);
          if (!marker?.startsWith(session + ':g')) continue;
          const id = /^([1-9]\d*):(e[1-9]\d*)$/.exec(marker.slice(session.length + 2));
          if (!id) continue;
          const number = Number(id[1]), ref = id[2], generation = session + ':g' + number;
          epoch = Math.max(epoch, number);
          found.push({weak:new WeakRef(node), marker, ref, session, generation, attr, number});
        }
        const active = Object.create(null);
        for (const mark of found) {
          const node = mark.weak.deref();
          if (dirty || mark.number !== epoch) { element.removeAttribute.call(node,attr); continue; }
          marks.push(mark);
          if (snapshotOptions.truncated) continue;
          const frame = ['IFRAME','FRAME'].includes(nameOf(node));
          const role = frame ? 'iframe' : locatorRoleOf(node);
          const name = frame ? '' : readName(node);
          if (role && !tables().presentation(role) && !snapshotOptions.truncated) active[mark.ref] = {role,name};
        }
        return {epoch,active};
      }
      if (snapshotOptions?.fingerprint) {
        if (snapshotOptions.marker) {
          const mark = marks.find(m => m.marker === snapshotOptions.marker);
          if (!mark || mark.weak.deref() !== root) return null;
        }
        const frame = ['IFRAME','FRAME'].includes(nameOf(root));
        const role = frame ? 'iframe' : locatorRoleOf(root);
        const name = frame ? '' : readName(root);
        if (snapshotOptions.truncated || !role || tables().presentation(role)) return null;
        return {role, name};
      }
    };
    return read(target,snapshotOptions);
  }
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
    protect:protectStrings, maskPasswordValues, remaining: 5000, maxDepth, maxChars, maxRefs, entries, truncated: false,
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
  return {wire, partial: options.truncated, title:options.title, url:options.url};
}
"#;

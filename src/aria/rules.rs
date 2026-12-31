// Keep selector validation and page-side state eligibility in sync.
macro_rules! filter_roles {
    ($($key:literal => $roles:literal),* $(,)?) => {
        pub(crate) const FILTER_ROLES: &[(&str, &str)] = &[$(($key, $roles)),*];
        pub(crate) const FILTER_TABLE: &str = concat!(
            "const filterRoles = () => ({__proto__:null,",
            $($key, ":'", $roles, "'.split(' '),",)* "});"
        );
    };
}

// Keep both rowheader entries in the expanded filter's validation message.
filter_roles! {
    "checked" => "checkbox menuitemcheckbox menuitemradio option radio switch treeitem",
    "pressed" => "button",
    "selected" => "columnheader gridcell option row rowheader tab treeitem",
    "expanded" => "application button checkbox columnheader combobox gridcell link listbox menuitem menuitemcheckbox menuitemradio row rowheader rowheader switch tab treeitem",
    "level" => "heading listitem row treeitem",
}

// Installed once per runtime. Only the inner query closure may retain elements.
pub(crate) const TABLES: &str = r#"
  const attrOf = Function.call.bind(element.getAttribute), hasAttr = Function.call.bind(element.hasAttribute);
  const closest = Function.call.bind(element.closest), rootOf = Function.call.bind(nodeProto.getRootNode);
  const ownerDoc = getter('ownerDocument'), textOf = getter('textContent');
  let contentEditable;
  const isEditableHost = el => el instanceof HTMLElement && (contentEditable ??= getter('isContentEditable', HTMLElement.prototype))(el);
  const reflectedLabels = Object.getOwnPropertyDescriptor(element, 'ariaLabelledByElements')?.get;
  const roleTag = el => {
    const tag = nameOf(el), code = tag.charCodeAt(0);
    return code >= 97 && code <= 122 ? tag.toUpperCase() : tag;
  };
  let roleTables;
  const tables = () => roleTables ??= buildTables();
  const buildTables = () => {
    const words = text => text.split(' ');
    const supports = filterRoles();
    // Roles without a native mapping. Add the rest while indexing nativeRoles.
    const knownRoles = { __proto__: null };
    for (const role of words('alert alertdialog application directory feed generic grid log marquee menu menubar menuitem menuitemcheckbox menuitemradio none note radiogroup scrollbar switch tab tablist tabpanel timer toolbar tooltip tree treegrid treeitem')) knownRoles[role] = true;
    supports.disabled = words('application button checkbox columnheader combobox composite grid gridcell group input link listbox menu menubar menuitem menuitemcheckbox menuitemradio option radio radiogroup row rowheader scrollbar searchbox select separator slider spinbutton switch tab tablist textbox toolbar tree treegrid treeitem');
    supports.required = words('checkbox combobox gridcell listbox radiogroup spinbutton textbox tree columnheader rowheader searchbox switch treegrid');
    supports.invalid = words('application checkbox columnheader combobox gridcell listbox radiogroup rowheader searchbox slider spinbutton switch textbox tree');
    const prohibited = words('caption code definition deletion emphasis generic insertion mark paragraph presentation strong subscript suggestion superscript term time');
    const fromContent = words('button cell checkbox columnheader gridcell heading link menuitem menuitemcheckbox menuitemradio option radio row rowheader switch tab tooltip treeitem');
    const inContent = words('caption code contentinfo definition deletion emphasis insertion list listitem mark none paragraph presentation region row rowgroup section strong subscript superscript table term time');
    supports.readonly = words('checkbox combobox grid gridcell listbox radiogroup slider spinbutton textbox columnheader rowheader searchbox switch treegrid');
    const explicitRoleOf = el => {
      const value = attrOf(el, 'role');
      if (value) for (const token of value.toLowerCase().split(' ')) {
        const role = token.trim();
        if (knownRoles[role]) return role;
      }
      return '';
    };
    const presentation = role => role === 'none' || role === 'presentation';
    const labelled = el => hasAttr(el, 'aria-label') || hasAttr(el, 'aria-labelledby');
    const noGlobalLabel = words('caption code deletion emphasis generic insertion paragraph presentation strong subscript superscript');
    const globals = 'atomic busy controls current describedby details dropeffect flowto grabbed hidden keyshortcuts live owns relevant'.split(' ').map(key => 'aria-' + key);
    const globalAria = (el, role) => (!noGlobalLabel.includes(role) && labelled(el)) ||
      (role !== 'generic' && hasAttr(el, 'aria-roledescription')) || globals.some(key => hasAttr(el, key));
    const tabIndex = el => !Number.isNaN(Number(String(attrOf(el, 'tabindex'))));
    const nativeDisabled = el => {
      const tag = roleTag(el);
      if (!['BUTTON','INPUT','SELECT','TEXTAREA','OPTION','OPTGROUP'].includes(tag)) return false;
      if (hasAttr(el, 'disabled') || (tag === 'OPTION' && closest(el, 'optgroup[disabled]'))) return true;
      const field = closest(el, 'fieldset[disabled]');
      return !!field && !field.querySelector(':scope > legend')?.contains(el);
    };
    const hasHref = el => hasAttr(el, 'href');
    const conflict = (el, role) => {
      if (globalAria(el, role)) return true;
      const tag = roleTag(el);
      return !nativeDisabled(el) && (tabIndex(el) || ['BUTTON','DETAILS','SELECT','TEXTAREA'].includes(tag) ||
        ((tag === 'A' || tag === 'AREA') && hasHref(el)) || (tag === 'INPUT' && !el.hidden));
    };
    const closestAcrossRoots = (el, css) => {
      while (el) {
        const found = closest(el, css);
        if (found) return found;
        const root = rootOf(el);
        el = root instanceof ShadowRoot ? host(root) : null;
      }
    };
    const landmark = el => !closestAcrossRoots(el, 'article:not([role]),aside:not([role]),main:not([role]),nav:not([role]),section:not([role]),[role=article],[role=complementary],[role=main],[role=navigation],[role=region]');
    const listBox = el => el.multiple || el.size > 1;
    const gridCell = el => {
      const table = closestAcrossRoots(el, 'table');
      return table && ['grid','treegrid'].includes(explicitRoleOf(table));
    };
    const headerKind = el => {
      const scope = attrOf(el, 'scope');
      if (scope === 'row' || scope === 'rowgroup') return 'row';
      if (scope === 'col' || scope === 'colgroup') return 'col';
      const neighbors = [preceding(el), following(el)];
      const row = lightParent(el);
      if (!neighbors[0] && !neighbors[1] && row && roleTag(row) === 'TR' &&
          closestAcrossRoots(row, 'table')?.rows.length <= 1) return '';
      return neighbors.some(n => n && roleTag(n) === 'TD' && (textOf(n).trim() || firstElement(n))) ? 'row' : 'col';
    };
    const requiredParents = { __proto__: null,
      DD: ['DL','DIV'], DT: ['DL','DIV'], DIV: ['DL'], LI: ['UL','OL'],
      TBODY: ['TABLE'], THEAD: ['TABLE'], TFOOT: ['TABLE'], TD: ['TR'], TH: ['TR'],
      TR: ['TABLE','THEAD','TBODY','TFOOT'],
    };
    const typedInput = (...types) => ({ __proto__: null,
      css: types.map(type => 'input[type=' + type + ' i]').join(','),
      test: el => types.includes(el.type),
    });
    const inputRoles = {
      __proto__: null,
      button: typedInput('button','file','image','reset','submit'),
      checkbox: typedInput('checkbox'), radio: typedInput('radio'),
      spinbutton: typedInput('number'), slider: typedInput('range'),
      combobox: { __proto__: null, css: 'input[list]', test: (el, refs) => {
        if (!['text','url','email','tel','search',''].includes(el.type)) return false;
        const list = refs(el, 'list')[0];
        return list && roleTag(list) === 'DATALIST';
      } },
      searchbox: typedInput('search'),
    };
    // The browser normalizes missing and unknown input types to text.
    const typed = Object.values(inputRoles).filter(rule => rule !== inputRoles.combobox).map(rule => rule.css);
    inputRoles.textbox = { __proto__: null, css: 'input:not(input[type=hidden i],' + typed.join(',') + ')', test: el => el.type !== 'hidden' };
    // Conditional entries are tested in order. Their keys also supply the CSS candidates.
    const nativeRoles = { __proto__: null,
      A: { __proto__: null, link: hasHref }, AREA: { __proto__: null, link: hasHref }, ARTICLE: 'article', ASIDE: 'complementary',
      BLOCKQUOTE: 'blockquote', BUTTON: 'button', CAPTION: 'caption', CODE: 'code', DATALIST: 'listbox',
      DD: 'definition', DEL: 'deletion', DETAILS: 'group', DFN: 'term', DIALOG: 'dialog', DT: 'term',
      EM: 'emphasis', FIELDSET: 'group', FIGURE: 'figure', FOOTER: { __proto__: null, contentinfo: landmark },
      FORM: { __proto__: null, form: labelled }, H1: 'heading', H2: 'heading', H3: 'heading', H4: 'heading',
      H5: 'heading', H6: 'heading', HEADER: { __proto__: null, banner: landmark }, HR: 'separator', HTML: 'document',
      IMG: { __proto__: null,
        presentation: el => attrOf(el, 'alt') === '' && !attrOf(el, 'title') && !globalAria(el) && !tabIndex(el),
        img: () => true,
      },
      INPUT: inputRoles,
      INS: 'insertion', LI: 'listitem', MAIN: 'main', MARK: 'mark', MATH: 'math', MENU: 'list',
      METER: 'meter', NAV: 'navigation', OL: 'list', OPTGROUP: 'group', OPTION: 'option',
      OUTPUT: 'status', P: 'paragraph', PROGRESS: 'progressbar', SEARCH: 'search',
      SECTION: { __proto__: null, region: labelled }, SELECT: { __proto__: null, listbox: listBox, combobox: () => true },
      STRONG: 'strong', SUB: 'subscript', SUP: 'superscript', SVG: 'img', TABLE: 'table',
      TBODY: 'rowgroup', TD: { __proto__: null, gridcell: gridCell, cell: () => true }, TEXTAREA: 'textbox',
      TFOOT: 'rowgroup', TH: { __proto__: null, rowheader: el => headerKind(el) === 'row', columnheader: el => headerKind(el) === 'col' },
      THEAD: 'rowgroup', TIME: 'time', TR: 'row', UL: 'list',
    };
    const candidates = { __proto__: null };
    for (const [tag, rule] of Object.entries(nativeRoles)) {
      const roles = typeof rule === 'string' ? [rule] : Object.keys(rule);
      if (typeof rule !== 'string')
        nativeRoles[tag] = roles.map(role => [role, tag === 'INPUT' ? rule[role].test : rule[role]]);
      if (requiredParents[tag]) roles.push('none', 'presentation');
      for (const role of roles) {
        knownRoles[role] = true;
        const css = tag === 'INPUT' ? rule[role].css : tag.toLowerCase();
        candidates[role] = (candidates[role] || '[role]') + ',' + css;
      }
    }
    return { __proto__: null, supports, knownRoles, nativeRoles, candidates, requiredParents, explicitRoleOf, presentation,
      conflict, nativeDisabled, prohibited, fromContent, inContent };
  };
  const roleSelector = (role, root) => (ownerDoc(root) || root).contentType === 'text/html'
    ? tables().candidates[role] || '[role]' : '*';
"#;

pub(crate) const ROLES: &str = r#"
  // Diagnostic snapshots share password masking. Only agents set a work limit.
  let snapshotOptions;
  const spend = () => {
    if (snapshotOptions?.remaining == null || snapshotOptions.remaining-- > 0) return true;
    snapshotOptions.truncated = true;
    return false;
  };
  const noRefs = [];
  const supportsState = (key, role) => tables().supports[key].includes(role);
  const idRefs = (el, attr) => {
    const entry = data(el);
    if (entry[attr]) return entry[attr];
    const raw = attrOf(el, attr);
    if (!raw) return entry[attr] = noRefs;
    const root = rootOf(el), nodes = [];
    if (typeOf(root) !== 9 && typeOf(root) !== 11) return entry[attr] = noRefs;
    for (const id of raw.split(/[ \t\n\f\r]+/)) {
      if (!spend()) break;
      const node = id && root.querySelector('#' + CSS.escape(id));
      if (node && !nodes.includes(node)) nodes.push(node);
    }
    return entry[attr] = nodes;
  };
  const implicitRole = el => {
    const { nativeRoles, requiredParents, presentation, conflict, explicitRoleOf } = tables();
    let tag = roleTag(el), role = nativeRoles[tag];
    if (!role) return '';
    if (typeof role !== 'string') {
      let match = '';
      for (const [key, test] of role) if (test(el, idRefs)) { match = key; break; }
      if (!match) return '';
      role = match;
    }
    while (requiredParents[tag]) {
      el = parentOf(el);
      if (!el) break;
      const parent = roleTag(el);
      if (!requiredParents[tag].includes(parent)) break;
      const inherited = explicitRoleOf(el);
      if (presentation(inherited) && !conflict(el, inherited)) return inherited;
      tag = parent;
    }
    return role;
  };
  const locatorRoleOf = el => {
    if (!el || typeOf(el) !== 1) return '';
    const entry = data(el);
    if (entry.role !== undefined) return entry.role;
    const { explicitRoleOf, presentation, conflict } = tables();
    const role = explicitRoleOf(el);
    if (!role) return entry.role = implicitRole(el);
    if (!presentation(role)) return entry.role = role;
    const native = implicitRole(el);
    return entry.role = conflict(el, native) ? native : role;
  };
  const ariaValue = (el, key) => attrOf(el, 'aria-' + key)?.toLowerCase();
  const checked = (el, mixed = true) => {
    if (roleTag(el) === 'INPUT') {
      if (mixed && el.indeterminate) return 'mixed';
      if (el.type === 'checkbox' || el.type === 'radio') return el.checked;
    }
    if (!supportsState('checked', locatorRoleOf(el))) return;
    const state = ariaValue(el, 'checked');
    return mixed && state === 'mixed' ? state : state === 'true';
  };
  // State queries follow labels. Role filters and visibility stay on the matched element.
  const stateTarget = el => {
    if (nativeMatch.call(el, 'input,textarea,select') || isEditableHost(el)) return el;
    const control = closest(el, 'button,[role=button],[role=checkbox],[role=radio]');
    if (control) return control;
    if (nativeMatch.call(el, 'a,option,optgroup,[role=link]')) return el;
    return closest(el, 'label')?.control || el;
  };
  const checkInfo = (el, follow = true) => {
    if (el && follow) el = stateTarget(el);
    const state = el ? checked(el, false) : undefined;
    const native = !!el && roleTag(el) === 'INPUT' && ['checkbox','radio'].includes(el.type);
    return { valid: state !== undefined, checked: !!state, indeterminate: !!el && checked(el) === 'mixed',
      native_input: native, native_radio: native && el.type === 'radio' };
  };
"#;

pub(crate) const DISABLED: &str = r#"
  const readonlyState = el => {
    if (['INPUT','TEXTAREA','SELECT'].includes(roleTag(el))) return hasAttr(el, 'readonly');
    if (supportsState('readonly', locatorRoleOf(el))) return ariaValue(el, 'readonly') === 'true';
    if (isEditableHost(el)) return false;
  };
  const editability = (target, disabled = disabledState(target)) => {
    const readonly = readonlyState(target);
    return readonly === undefined ? null : disabled ? 'disabled' : readonly ? 'readOnly' : 'editable';
  };
  const editableState = el => {
    const state = editability(stateTarget(el));
    return state === null ? null : state === 'editable';
  };
  const inheritedDisabled = el => {
    const path = [];
    let result = false;
    for (; el; el = parentOf(el)) {
      const entry = data(el);
      if (entry.ariaDisabled !== undefined) { result = entry.ariaDisabled; break; }
      path.push(entry);
      const state = ariaValue(el, 'disabled');
      if (state === 'true' || state === 'false') { result = state === 'true'; break; }
    }
    for (const entry of path) entry.ariaDisabled = result;
    return result;
  };
  const disabledState = el => tables().nativeDisabled(el) || (supportsState('disabled', locatorRoleOf(el)) && inheritedDisabled(el));
"#;

pub(crate) const STATES: &str = r#"
  const pressed = el => {
    if (!supportsState('pressed', locatorRoleOf(el))) return false;
    const value = ariaValue(el, 'pressed');
    return value === 'mixed' ? value : value === 'true';
  };
  const expanded = el => {
    if (roleTag(el) === 'DETAILS') return el.open;
    if (!supportsState('expanded', locatorRoleOf(el))) return;
    const value = ariaValue(el, 'expanded');
    return value === undefined ? undefined : value === 'true';
  };
  const selected = el => roleTag(el) === 'OPTION' ? el.selected :
    supportsState('selected', locatorRoleOf(el)) && ariaValue(el, 'selected') === 'true';
  const level = el => {
    const tag = roleTag(el);
    if (/^H[1-6]$/.test(tag)) return Number(tag[1]);
    const value = Number(attrOf(el, 'aria-level'));
    return Number.isInteger(value) && value > 0 && supportsState('level', locatorRoleOf(el)) ? value : 0;
  };
  const required = el => (['INPUT','SELECT','TEXTAREA'].includes(roleTag(el)) && hasAttr(el, 'required')) ||
    (supportsState('required', locatorRoleOf(el)) && ariaValue(el, 'required') === 'true');
  const invalid = el => {
    const value = ariaValue(el, 'invalid');
    if (!value?.trim() || value === 'false') return false;
    return value === 'spelling' || value === 'grammar' ? value : true;
  };
  const states = { __proto__: null, checked, disabled: disabledState, expanded, invalid, level, pressed, required, selected };
"#;

pub(crate) const HIDDEN: &str = r#"
  const ariaStyle = el => data(el).style ??= getComputedStyle(el);
  const ignored = el => ['SCRIPT','STYLE','NOSCRIPT','TEMPLATE'].includes(roleTag(el));
  const excluded = el => {
    const path = [];
    let result = false;
    for (; el; el = parentOf(el)) {
      const entry = data(el);
      if (entry.excluded !== undefined) { result = entry.excluded; break; }
      path.push(entry);
      const parent = lightParent(el);
      if ((parent && shadow(parent) && !slotOf(el)) || ariaStyle(el).display === 'none' ||
          ariaValue(el, 'hidden') === 'true') { result = true; break; }
    }
    for (const entry of path) entry.excluded = result;
    return result;
  };
  const ariaBox = el => {
    if (ignored(el)) return false;
    const tag = nameOf(el), style = ariaStyle(el);
    if (tag !== 'SLOT' && style.display === 'contents') return;
    return (tag === 'SLOT' || (tag === 'OPTION' && closest(el, 'select')) || hasBox(el, style)) && !excluded(el);
  };
  const isHiddenForAria = el => !hasContents(el, 'aria', ariaBox, undefined, snapshotOptions && spend);
"#;

pub(crate) const NORMALIZE: &str = r#"
  const normalize = value => String(value ?? '').replace(/[\u200b\u00ad]/g, '').replace(/\s+/g, ' ').trim();
"#;

pub(crate) const NAMES: &str = r#"
  const flat = value => value.replace(/[\u200b\u00ad]/g, '').replace(/[^\S\u00a0]+/g, ' ').trim();
  const masked = el => snapshotOptions?.maskPasswordValues && roleTag(el) === 'INPUT' && el.type === 'password';
  const controlValue = (el, attribute = false) => masked(el) ? '••••••' : attribute ? attrOf(el, 'value') : el.value;
  const limited = nodes => {
    if (!snapshotOptions) return nodes;
    const result = [];
    for (const item of nodes) {
      if (!spend()) break;
      result.push(item);
    }
    return result;
  };
  const labelledBy = el => data(el).labelledBy ??= limited(reflectedLabels?.call(el) || idRefs(el, 'aria-labelledby'));
  const labelsOf = el => {
    const tag = roleTag(el);
    if (/^(INPUT|BUTTON|METER|OUTPUT|PROGRESS|SELECT|TEXTAREA)$/.test(tag)) return limited(el.labels || noRefs);
    if (!tag.includes('-')) return noRefs;
    const root = rootOf(el), entry = data(root);
    if (!entry.labels) {
      entry.labels = true;
      const labels = [...limited(query(root, 'label'))];
      if (nameOf(root) === 'LABEL') labels.unshift(root);
      for (const label of labels) {
        const control = label.control;
        if (!control) continue;
        (data(control).customLabels ??= []).push(label);
      }
    }
    return data(el).customLabels || noRefs;
  };
  const embeddedText = el => {
    if (!snapshotOptions) return textOf(el);
    let text = '', child = first(el);
    while (child && spend()) {
      if (typeOf(child) === 3) text += child.nodeValue;
      if (first(child)) child = first(child);
      else {
        while (child !== el && !next(child)) child = parentNode(child);
        if (child === el) break;
        child = next(child);
      }
    }
    return text;
  };
  const optionLabel = el => ['OPTION','OPTGROUP'].includes(roleTag(el)) && attrOf(el, 'label')?.trim();
  const renderedText = text => {
    const el = lightParent(text);
    return !el || !((shadow(el) && !text.assignedSlot) || (roleTag(el) === 'DETAILS' && !el.open) ||
      (roleTag(el) === 'OPTION' && optionLabel(el)));
  };
  const composedChildren = function* (el, forName = false, snapshotDocument) {
    const assigned = nameOf(el) === 'SLOT' ? el.assignedNodes() : null;
    if (assigned?.length) {
      for (const child of assigned) {
        if (!spend()) return;
        yield child;
      }
      if (forName) return;
    } else {
      for (const tree of [el, shadow(el)]) if (tree) {
        for (let child = first(tree); child; child = next(child)) {
          if (!spend()) return;
          if (!(typeOf(child) === 1 ? slotOf(child) : child.assignedSlot)) yield child;
        }
      }
    }
    // Snapshot placement resolves ownership in the document. Names use the local root.
    if (snapshotDocument) {
      const ids = attrOf(el, 'aria-owns');
      if (ids) for (const id of ids.split(/\s+/)) {
        if (!spend()) return;
        const child = id && Document.prototype.getElementById.call(snapshotDocument, id);
        if (child) yield child;
      }
      return;
    }
    for (const child of idRefs(el, 'aria-owns')) {
      if (!spend()) return;
      if (!forName || !slotOf(child)) yield child;
    }
  };
  const cssUnescape = value => value.replace(/\\(?:([a-f\d]{1,6})[ \t\r\n\f]?|(.))/gi, (_, hex, literal) => {
    if (!hex) return literal;
    const code = parseInt(hex, 16);
    return String.fromCodePoint(!code || code > 0x10ffff || (code >= 0xd800 && code <= 0xdfff) ? 0xfffd : code);
  });
  // Only a top-level slash starts alternative text. URLs and quoted strings can contain slashes.
  const parseContent = (el, value, pseudo) => {
    let result = '', depth = 0, usable = !!pseudo;
    for (const [token, attr] of value.matchAll(/"(?:\\[\s\S]|[^"\\])*"|'(?:\\[\s\S]|[^'\\])*'|attr\(\s*([-\w\u0080-\uffff]+)\s*\)|\S/g)) {
      if (token === '(') ++depth;
      if (token === ')') --depth;
      if (token === '/' && !depth) { result = ''; usable = true; }
      else if (attr) result += attrOf(el, attr) || '';
      else if (token.length > 1) result += cssUnescape(token.slice(1, -1));
      else usable = false;
    }
    return usable ? result : undefined;
  };
  const cssContent = (el, pseudo) => {
    const entry = data(el), key = pseudo || 'content';
    if (key in entry) return entry[key];
    // Computed CSS may already have substituted attr(value).
    if (masked(el)) return;
    let result;
    if (pseudo !== '::before' || !['OPTION','OPTGROUP'].includes(roleTag(el)) || !hasAttr(el, 'label')) {
      const style = pseudo ? getComputedStyle(el, pseudo) : ariaStyle(el);
      const value = style.content;
      if (value && value !== 'none' && value !== 'normal' && style.display !== 'none' && style.visibility !== 'hidden') {
        result = parseContent(el, value, pseudo);
        if (pseudo && result !== undefined && style.display !== 'inline') result = ' ' + result + ' ';
      }
    }
    return entry[key] = result;
  };
  const ownedMatches = (el, css) => {
    const result = [...limited(query(el, css))];
    for (const node of idRefs(el, 'aria-owns')) {
      if (!spend()) break;
      if (nativeMatch.call(node, css)) result.push(node);
      for (const match of limited(query(node, css))) result.push(match);
    }
    return result;
  };
  const selectedOptions = (el, role) => {
    if (roleTag(el) === 'SELECT') {
      const options = [...limited(el.selectedOptions)];
      return options.length || !el.options.length ? options : [el.options[0]];
    }
    const list = role === 'listbox' ? el : ownedMatches(el, '*').find(n => locatorRoleOf(n) === 'listbox');
    return list ? ownedMatches(list, '[aria-selected="true" i]').filter(n => locatorRoleOf(n) === 'option') : [];
  };
  // A new native alternative replaces only the previous native reference.
  const reference = el => isHiddenForAria(el) ? 'hidden' : 'visible';
  const hiddenReference = ctx => ctx.by === 'hidden' || ctx.native === 'hidden' ||
    ctx.label === 'hidden' || ctx.description === 'hidden';
  // Suspend each parent while computing a child's name. A long label or ownership
  // chain must not use one JavaScript call frame per descendant.
  const alternative = (el, ctx, walk) => {
    const stack = [nameSteps(el, ctx, walk)];
    let result;
    while (stack.length) {
      const step = stack[stack.length - 1].next(result);
      if (step.done) {
        result = step.value;
        stack.pop();
      } else {
        stack.push(step.value);
        result = undefined;
      }
    }
    return result;
  };
  const nameSteps = function* (el, ctx, walk) {
    if (walk.seen.has(el) || !spend()) return '';
    if (!walk.includeHidden && (hiddenReference(ctx) ? ignored(el) : isHiddenForAria(el))) {
      walk.seen.add(el);
      return '';
    }
    const refs = labelledBy(el);
    if (!ctx.by && refs.length) {
      const parts = [];
      for (const ref of refs) parts.push(yield nameSteps(ref, { by: reference(ref) }, walk));
      const text = parts.join(' ');
      if (text) {
        return text;
      }
    }
    walk.seen.add(el);
    const role = locatorRoleOf(el), tag = roleTag(el), type = tag === 'INPUT' ? el.type : '';
    const child = ctx.self ? { descendant: true } : ctx;
    const own = text => {
      if (text && walk.elements) walk.elements.push(el);
      return text || '';
    };
    if ((ctx.label || ctx.by || ctx.descendant) && !refs.includes(el)) {
      if (role === 'textbox' || role === 'searchbox')
        return own(tag === 'INPUT' || tag === 'TEXTAREA' ? controlValue(el) : embeddedText(el));
      if (role === 'combobox' || role === 'listbox') {
        const options = selectedOptions(el, role);
        if (!options.length && tag === 'INPUT') return own(controlValue(el));
        const parts = [];
        for (const node of options) parts.push(yield nameSteps(node, child, walk));
        return parts.join(' ');
      }
      if (['meter','progressbar','scrollbar','slider','spinbutton'].includes(role))
        return own(attrOf(el, 'aria-valuetext') ?? attrOf(el, 'aria-valuenow') ?? controlValue(el, true));
      if (role === 'menu') return '';
    }
    const label = attrOf(el, 'aria-label');
    if (label?.trim()) {
      return own(label);
    }
    const title = attrOf(el, 'title') || '';
    const { presentation, fromContent, inContent } = tables();
    if (!presentation(role)) {
      if (['button','submit','reset'].includes(type)) {
        if (controlValue(el).trim()) return own(controlValue(el));
        return own(type === 'submit' ? 'Submit' : type === 'reset' ? 'Reset' : title);
      }
      const image = type === 'image' || type === 'file';
      if (image ? !ctx.by : !refs.length) {
        const labels = labelsOf(el);
        if (labels.length) {
          const parts = [];
          for (const n of labels) parts.push(yield nameSteps(n, { label: reference(n) }, walk));
          return parts.filter(Boolean).join(' ');
        }
      }
      if (type === 'file') return own('Choose File');
      if (type === 'image' || tag === 'IMG' || tag === 'AREA') {
        const alt = attrOf(el, 'alt');
        return own(alt?.trim() ? alt : type === 'image' && !title.trim() ? 'Submit' : title);
      }
      if (!refs.length && ['INPUT','TEXTAREA','OUTPUT','PROGRESS','METER','SELECT'].includes(tag)) {
        const placeholder = tag === 'TEXTAREA' || ['text','password','number','search','tel','email','url'].includes(type);
        return own(title || (placeholder && attrOf(el, 'placeholder')));
      }
      if (optionLabel(el)) return own(attrOf(el, 'label'));
      const caption = tag === 'TABLE' ? 'CAPTION' : !refs.length &&
        (tag === 'FIELDSET' ? 'LEGEND' : tag === 'FIGURE' ? 'FIGCAPTION' : '');
      if (caption) {
        for (let n = firstElement(el); n && spend(); n = following(n)) if (roleTag(n) === caption)
          return yield nameSteps(n, { ...child, native: reference(n) }, walk);
        if (tag !== 'TABLE') return own(title);
        if (attrOf(el, 'summary')) return own(attrOf(el, 'summary'));
      }
      if (tag === 'SVG' || el.ownerSVGElement) {
        for (let n = firstElement(el); n && spend(); n = following(n)) if (roleTag(n) === 'TITLE' && n.ownerSVGElement)
          return yield nameSteps(n, { ...child, by: reference(n) }, walk);
        if (tag === 'A' && attrOf(el, 'xlink:title')?.trim()) return own(attrOf(el, 'xlink:title'));
      }
    }
    if (ctx.by || ctx.label || ctx.native || ctx.description || fromContent.includes(role) ||
        (ctx.descendant && (!role || inContent.includes(role))) || (tag === 'SUMMARY' && !presentation(role))) {
      // Only cache as a future top-level name. Reference and embedded-control
      // contexts must still traverse descendants with their own visited set.
      let plain = !walk.elements && ctx.descendant && !ctx.native && !ctx.by && !ctx.label && !ctx.description &&
        !snapshotOptions && !walk.includeHidden && tag === 'DIV' &&
        role === 'button' && !refs.length && !hasAttr(el, 'aria-owns') && !shadow(el);
      let text = cssContent(el, '::before') || '';
      const replacement = cssContent(el);
      if (replacement !== undefined) text += replacement;
      else for (const node of composedChildren(el, true)) {
        if (typeOf(node) === 3) {
          if (walk.includeHidden || hiddenReference(child) || renderedText(node)) text += node.nodeValue;
        } else if (typeOf(node) === 1) {
          if (plain && walk.seen.has(node)) plain = false;
          const part = yield nameSteps(node, child, walk);
          if (plain && !walk.plain?.has(node)) plain = false;
          text += (ariaStyle(node).display || 'inline') === 'inline' && nameOf(node) !== 'BR' ? part : ' ' + part + ' ';
        }
      }
      text += cssContent(el, '::after') || '';
      if (text.trim()) {
        if (plain) {
          (walk.plain ??= new WeakSet()).add(el);
          data(el)[walk.snapshot ? 'snapshotName' : 'name'] = {text:walk.snapshot ? normalize(text) : flat(text)};
        }
        return own(text);
      }
      if (text && !ctx.self) return text;
    }
    return (!presentation(role) || tag === 'IFRAME' || tag === 'FRAME') && title.trim() ? own(title) : '';
  };
  const nameInfo = (el, includeHidden = false, snapshot = false, collect = false) => {
    const entry = data(el), key = snapshot ? 'snapshotName' : includeHidden ? 'hiddenName' : 'name';
    if (entry[key] && !collect) return entry[key];
    const walk = { includeHidden, snapshot, seen: new WeakSet() };
    if (collect) walk.elements = [];
    const raw = tables().prohibited.includes(locatorRoleOf(el)) ? '' : alternative(el, { self: true }, walk);
    const text = snapshot ? normalize(raw) : flat(raw);
    if (collect) return {text, elements:walk.elements};
    return entry[key] = {text};
  };
  const accessibleName = (el, includeHidden) => nameInfo(el, includeHidden).text;
  const referencedText = (el, attr, includeHidden) => {
    const parts = idRefs(el, attr).map(ref =>
      alternative(ref, { description: reference(ref) }, { seen: new WeakSet(), includeHidden }));
    return attr === 'aria-errormessage' ? parts.map(flat).join(' ').trim() : flat(parts.join(' '));
  };
  const accessibleDescription = (el, includeHidden) => data(el)[includeHidden ? 'hiddenDescription' : 'description'] ??=
    hasAttr(el, 'aria-describedby') ? referencedText(el, 'aria-describedby', includeHidden) :
    flat(attrOf(el, 'aria-description') ?? attrOf(el, 'title') ?? '');
  const accessibleError = el => invalid(el) || el.validity?.valid === false ? referencedText(el, 'aria-errormessage') : '';
"#;

pub(super) const SNAPSHOT: &str = r#"
const ariaSnapshot = (function(el, maxDepth, aiMode) {
if (!el) throw new Error('No element matches locator');
let refCounter = 0;

const hiddenByClosedDetails = node => {
  let current = node;
  while (current && typeOf(current) === 1) {
    if (current !== node && (current.tagName || '') === 'DETAILS' && !current.open) {
      const summary = Array.from(current.children || []).find(child => (child.tagName || '') === 'SUMMARY') || null;
      if (!summary || (node !== summary && !summary.contains(node))) return true;
    }
    current = parentOf(current);
  }
  return false;
};
const isHiddenForAria = (node, style) => {
  if (!node || node.nodeType !== 1) return true;
  if (node.hasAttribute('hidden')) return true;
  if (String(node.getAttribute('aria-hidden') || '').toLowerCase() === 'true') return true;
  if (hiddenByClosedDetails(node)) return true;
  const view = (node.ownerDocument && node.ownerDocument.defaultView) || window;
  const computedStyle = style || view.getComputedStyle(node);
  return computedStyle.display === 'none' || computedStyle.visibility === 'hidden';
};
const rawScalar = value => {
  const raw = String(value ?? '');
  const normalized = normalize(raw);
  return raw === normalized ? normalized : JSON.stringify(raw);
};
const needsQuotedYamlScalar = value => {
  const normalized = normalize(value);
  if (!normalized) return false;
  if (/^[-#\[\]{},&*!|>'"%@`]/.test(normalized)) return true;
  return /:\s/.test(normalized);
};
const yamlScalar = value => {
  const normalized = normalize(value);
  if (/^".*"$/.test(normalized)) return normalized;
  return needsQuotedYamlScalar(normalized) ? JSON.stringify(normalized) : normalized;
};
const yamlEscapeValueIfNeeded = value => {
  const raw = String(value ?? '');
  if (!yamlStringNeedsQuotes(raw)) return raw;
  return '"' + raw.replace(/[\\"\x00-\x1f\x7f-\x9f]/g, char => {
    if (char === '\\') return '\\\\';
    if (char === '"') return '\\"';
    if (char === '\b') return '\\b';
    if (char === '\f') return '\\f';
    if (char === '\n') return '\\n';
    if (char === '\r') return '\\r';
    if (char === '\t') return '\\t';
    return '\\x' + char.charCodeAt(0).toString(16).padStart(2, '0');
  }) + '"';
};
const yamlStringNeedsQuotes = value => {
  const raw = String(value ?? '');
  if (!raw) return true;
  if (/^\s|\s$/.test(raw)) return true;
  if (/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f-\x9f]/.test(raw)) return true;
  if (/^-/.test(raw)) return true;
  if (/[\n:](\s|$)/.test(raw)) return true;
  if (/\s#/.test(raw)) return true;
  if (/[\n\r]/.test(raw)) return true;
  if (/^[&*\],?!>|@"'#%]/.test(raw)) return true;
  if (/[{}`]/.test(raw)) return true;
  if (/^\[/.test(raw)) return true;
  if (!isNaN(Number(raw)) || ['y', 'n', 'yes', 'no', 'true', 'false', 'on', 'off', 'null'].includes(raw.toLowerCase())) return true;
  return false;
};
const roleValueLabelPattern = /^[a-z]+(?: "[^"]*")?(?: \[[^\]]+\])*: /;
const yamlLabel = value => {
  const normalized = normalize(value);
  if (!needsQuotedYamlScalar(normalized) || roleValueLabelPattern.test(normalized)) return normalized;
  return `'${normalized.replace(/'/g, "''")}'`;
};
const ownText = node => Array.from(node.childNodes || [])
  .filter(child => child.nodeType === Node.TEXT_NODE)
  .map(child => normalize(child.textContent))
  .filter(Boolean)
  .join(' ');
const quoted = value => JSON.stringify(normalize(value));
const quotedName = value => {
  const normalized = normalize(value);
  return normalized.startsWith('/') && normalized.endsWith('/') ? normalized : JSON.stringify(normalized);
};
const snapshotDescendantText = (node, root) => {
  if (!node) return '';
  if (node.nodeType === Node.TEXT_NODE) return node.textContent || '';
  if (node.nodeType !== Node.ELEMENT_NODE) return '';
  const tag = node.tagName || '';
  const view = (node.ownerDocument && node.ownerDocument.defaultView) || window;
  const style = node === root ? null : view.getComputedStyle(node);
  const hidden = node !== root && isHiddenForAria(node, style);
  let text = '';
  if (!hidden) {
    if (tag === 'IMG') text = node.getAttribute('alt') || node.getAttribute('title') || '';
    else if (String(tag).toLowerCase() === 'svg') {
      const title = node.querySelector('title');
      text = title ? title.textContent || '' : node.getAttribute('title') || '';
    } else if (String(node.getAttribute('role') || '').trim().split(/\s+/).filter(Boolean)[0] === 'img') {
      text = node.getAttribute('aria-label') || node.getAttribute('title') || '';
    } else {
      text = Array.from(node.childNodes || []).map(child => snapshotDescendantText(child, root)).join('');
    }
  }
  if (node === root) return text;
  const display = style.display || 'inline';
  return display !== 'inline' || tag === 'BR' ? ` ${text} ` : text;
};
const labelContent = node => snapshotDescendantText(node, node) || node.innerText || node.textContent || '';
const referencedLabel = node => referencedText(node, 'aria-labelledby', null, labelContent);
const labelText = node => {
  if (!node) return '';
  const labelledBy = referencedLabel(node);
  if (labelledBy) return labelledBy;
  const ariaLabel = node.getAttribute('aria-label');
  if (ariaLabel) return ariaLabel;
  if (node.labels && node.labels.length) {
    return Array.from(node.labels).map(labelContent).join(' ');
  }
  return '';
};
const nativeImageRoleOf = node => {
  if (node.hasAttribute('alt') && node.getAttribute('alt') === '') {
    if (labelText(node)) return 'img';
    if (normalize(node.getAttribute('title') || '')) return 'img';
    if (node.hasAttribute('tabindex')) return 'img';
    return null;
  }
  return 'img';
};
const ariaSnapshotPresentationalTableConflictRoleOf = node => {
  if ((node.tagName || '') !== 'TABLE') return null;
  if (!presentationalRoleOf(node)) return null;
  return node.hasAttribute('tabindex') || labelText(node) ? 'table' : null;
};
const ariaSnapshotFlatteningTableRoleFor = node => {
  const tag = node.tagName || '';
  if (!['THEAD', 'TBODY', 'TFOOT', 'TR', 'TD', 'TH'].includes(tag)) return '';
  let current = parentOf(node);
  while (current && typeOf(current) === 1) {
    if ((current.tagName || '') === 'TABLE') {
      const role = presentationalRoleOf(current);
      return role && !ariaSnapshotPresentationalTableConflictRoleOf(current) ? role : '';
    }
    current = parentOf(current);
  }
  return '';
};
const ariaSnapshotPresentationalConflictNativeRoleOf = node => {
  const tag = node.tagName || '';
  const type = String(node.getAttribute('type') || 'text').toLowerCase();
  if (tag === 'BUTTON') return 'button';
  if (tag === 'A' && node.hasAttribute('href')) return 'link';
  if (tag === 'IMG' || String(tag).toLowerCase() === 'svg') return node.hasAttribute('tabindex') || labelText(node) ? 'img' : null;
  if (tag === 'TABLE') return ariaSnapshotPresentationalTableConflictRoleOf(node);
  if (tag === 'SELECT') return node.multiple || Number(node.getAttribute('size') || 0) > 1 ? 'listbox' : 'combobox';
  if (tag === 'TEXTAREA') return 'textbox';
  if (tag === 'INPUT') {
    if (type === 'checkbox') return 'checkbox';
    if (type === 'radio') return 'radio';
    if (type === 'range') return 'slider';
    if (type === 'search') return 'searchbox';
    if (type === 'number') return 'spinbutton';
    if (['button', 'submit', 'reset', 'image', 'file'].includes(type)) return 'button';
    if (!['hidden', 'file', 'image'].includes(type)) return 'textbox';
  }
  return null;
};
const ariaSnapshotHasScopedLandmarkAncestor = node => {
  let current = node ? parentOf(node) : null;
  while (current && typeOf(current) === 1) {
    const tag = current.tagName || '';
    if (['ARTICLE', 'ASIDE', 'MAIN', 'NAV', 'SECTION'].includes(tag)) return true;
    const role = explicitRoleOf(current);
    if (['article', 'complementary', 'main', 'navigation', 'region'].includes(role)) return true;
    current = parentOf(current);
  }
  return false;
};
const elementText = node => normalize(node.innerText || node.textContent ||
  (node.localName !== 'button' && node.value) || node.getAttribute('title') || '');
const roleOf = node => {
  if (!node || node.nodeType !== 1) return null;
  if (ariaSnapshotFlatteningTableRoleFor(node)) return null;
  const explicit = explicitRoleOf(node);
  if (explicit) return ['none', 'presentation'].includes(explicit) ? ariaSnapshotPresentationalConflictNativeRoleOf(node) : explicit;
  const tag = String(node.tagName || '').toUpperCase();
  const type = String(node.getAttribute('type') || '').toLowerCase();
  if (tag === 'HTML') return 'document';
  if (tag === 'MAIN') return 'main';
  if (tag === 'NAV') return 'navigation';
  if (tag === 'HEADER') return ariaSnapshotHasScopedLandmarkAncestor(node) ? null : 'banner';
  if (tag === 'FOOTER') return ariaSnapshotHasScopedLandmarkAncestor(node) ? null : 'contentinfo';
  if (tag === 'ASIDE') return 'complementary';
  if (tag === 'ARTICLE') return 'article';
  if (tag === 'BLOCKQUOTE') return 'blockquote';
  if (tag === 'CAPTION') return 'caption';
  if (tag === 'CODE') return 'code';
  if (tag === 'DEL') return 'deletion';
  if (tag === 'EM') return 'emphasis';
  if (tag === 'INS') return 'insertion';
  if (tag === 'FORM') return labelText(node) ? 'form' : null;
  if (tag === 'SECTION') return labelText(node) ? 'region' : null;
  if (/^H[1-6]$/.test(tag)) return 'heading';
  if (tag === 'BUTTON') return 'button';
  if (tag === 'A' && node.hasAttribute('href')) return 'link';
  if (tag === 'AREA' && node.hasAttribute('href')) return 'link';
  if (tag === 'IMG') return nativeImageRoleOf(node);
  if (String(tag).toLowerCase() === 'svg') return 'img';
  if (tag === 'FIGURE') return 'figure';
  if (tag === 'DFN' || tag === 'DT') return 'term';
  if (tag === 'DD') return 'definition';
  if (String(tag).toLowerCase() === 'math') return 'math';
  if (tag === 'MARK') return 'mark';
  if (tag === 'UL' || tag === 'OL') return 'list';
  if (tag === 'MENU') return 'list';
  if (tag === 'LI') return 'listitem';
  if (tag === 'P') return 'paragraph';
  if (tag === 'SEARCH') return 'search';
  if (tag === 'STRONG') return 'strong';
  if (tag === 'SUB') return 'subscript';
  if (tag === 'SUP') return 'superscript';
  if (tag === 'TIME') return 'time';
  if (tag === 'HR') return 'separator';
  if (tag === 'DETAILS' || tag === 'FIELDSET') return 'group';
  if (tag === 'DIALOG') return 'dialog';
  if (tag === 'IFRAME') return 'iframe';
  if (tag === 'TABLE') return 'table';
  if (['THEAD', 'TBODY', 'TFOOT'].includes(tag)) return 'rowgroup';
  if (tag === 'TR') return 'row';
  if (tag === 'TH') {
    const scope = String(node.getAttribute('scope') || '').toLowerCase();
    if (scope === 'col' || scope === 'colgroup') return 'columnheader';
    if (scope === 'row' || scope === 'rowgroup') return 'rowheader';
    return node.closest('thead') ? 'columnheader' : 'rowheader';
  }
  if (tag === 'TD') return 'cell';
  if (tag === 'SELECT') return node.multiple || Number(node.getAttribute('size') || 0) > 1 ? 'listbox' : 'combobox';
  if (tag === 'OPTGROUP') {
    const parent = parentOf(node);
    return parent && (parent.tagName || '') === 'SELECT' && (parent.multiple || Number(parent.getAttribute('size') || 0) > 1) ? 'group' : null;
  }
  if (tag === 'OPTION') return 'option';
  if (tag === 'PROGRESS') return 'progressbar';
  if (tag === 'METER') return 'meter';
  if (tag === 'OUTPUT') return 'status';
  if (tag === 'TEXTAREA') return 'textbox';
  if (tag === 'INPUT') {
    if (type === 'checkbox') return 'checkbox';
    if (type === 'radio') return 'radio';
    if (type === 'search') return 'searchbox';
    if (type === 'number') return 'spinbutton';
    if (type === 'range') return 'slider';
    if (type === 'button' || type === 'submit' || type === 'reset' || type === 'image' || type === 'file') return 'button';
    if (!['hidden', 'file', 'image', 'range'].includes(type)) return 'textbox';
  }
  return null;
};
const nameFor = (node, role) => {
  if (role === 'iframe') return '';
  if (role === 'term' || role === 'definition' || role === 'generic' || role === 'mark') return '';
  const explicit = labelText(node);
  if (explicit) return normalize(explicit);
  if (role === 'table' && (node.tagName || '') === 'TABLE') {
    const caption = node.querySelector('caption');
    return normalize(caption ? caption.innerText || caption.textContent || '' : '');
  }
  if (role === 'group' && (node.tagName || '') === 'FIELDSET') {
    const legend = node.querySelector('legend');
    return normalize(legend ? legend.innerText || legend.textContent || '' : '');
  }
  if ([
    'alert', 'alertdialog', 'application', 'article', 'banner', 'combobox',
    'complementary', 'contentinfo', 'dialog', 'directory', 'document', 'feed',
    'form', 'grid', 'group', 'list', 'listbox', 'listitem', 'log', 'main',
    'marquee', 'menubar', 'menu', 'navigation', 'note', 'radiogroup', 'region',
    'rowgroup', 'scrollbar', 'search', 'separator', 'status', 'table',
    'tablist', 'tabpanel', 'timer', 'toolbar', 'tree', 'treegrid',
  ].includes(role)) return '';
  if (role === 'figure') {
    const caption = node.querySelector('figcaption');
    return normalize(caption ? caption.innerText || caption.textContent || '' : node.getAttribute('title') || '');
  }
  if (role === 'math') return normalize(node.getAttribute('title') || '');
  if (role === 'img' && String(node.tagName || '').toLowerCase() === 'svg') {
    const title = node.querySelector('title');
    return normalize(title ? title.textContent || '' : node.getAttribute('title') || '');
  }
  if (role === 'img') return normalize(node.getAttribute('alt') || node.getAttribute('title') || '');
  if (role === 'link' && (node.tagName || '') === 'AREA') return normalize(node.getAttribute('alt') || node.getAttribute('title') || '');
  if (role === 'textbox' || role === 'searchbox') return normalize(node.getAttribute('title') || node.getAttribute('placeholder') || '');
  if (role === 'button' && String(node.tagName || '').toUpperCase() === 'INPUT') {
    const button = inputButtonName(node, String(node.getAttribute('type') || '').toLowerCase());
    if (button !== null) return normalize(button);
  }
  if ([
    'button', 'heading', 'link', 'option', 'checkbox', 'radio', 'listitem',
    'paragraph', 'row', 'cell', 'columnheader', 'gridcell', 'rowheader', 'tab', 'switch',
    'menuitem', 'menuitemcheckbox', 'menuitemradio', 'tooltip', 'treeitem',
  ].includes(role)) {
    return normalize(snapshotDescendantText(node, node) || ownText(node) || elementText(node));
  }
  return normalize(node.getAttribute('title') || '');
};
const comparableScalar = value => {
  const normalized = normalize(value);
  if (normalized.length >= 2 && normalized.startsWith('"') && normalized.endsWith('"')) {
    try {
      return normalize(JSON.parse(normalized));
    } catch {
      return normalized;
    }
  }
  return normalized;
};
const authorLabeledValueFor = (node, role, name) => {
  const authorName = normalize(labelText(node));
  if (!authorName || !name || authorName !== normalize(name)) return '';
  const tag = node.tagName || '';
  const type = String(node.getAttribute('type') || '').toLowerCase();
  if (tag === 'INPUT') {
    if (role !== 'button' || !['button', 'submit', 'reset', 'image'].includes(type)) return '';
  }
  const value = elementText(node);
  return value && normalize(value) !== normalize(name) ? value : '';
};
const valueFor = (node, role, semanticChildren, name) => {
  if (role === 'document' && (node.tagName || '') === 'HTML') return '';
  const authorValueRoles = new Set([
    'button', 'checkbox', 'columnheader', 'cell', 'gridcell', 'heading',
    'link', 'listitem', 'menuitem', 'menuitemcheckbox', 'menuitemradio',
    'option', 'radio', 'row', 'rowheader', 'switch', 'tab', 'tooltip',
    'treeitem'
  ]);
  const authorValue = authorValueRoles.has(role) ? authorLabeledValueFor(node, role, name) : '';
  if (authorValue && role !== 'link') return authorValue;
  if (['blockquote', 'caption', 'code', 'definition', 'deletion', 'emphasis', 'insertion', 'mark', 'paragraph', 'search', 'strong', 'term', 'time'].includes(role)) {
    return semanticChildren.length === 0 ? elementText(node) : '';
  }
  if ([
    'alert', 'alertdialog', 'application', 'banner', 'combobox', 'contentinfo',
    'directory', 'document', 'feed', 'form', 'grid', 'group', 'list',
    'listitem', 'log', 'main', 'marquee', 'navigation', 'note', 'region',
    'rowgroup', 'scrollbar', 'search', 'table', 'tabpanel', 'timer', 'toolbar',
    'treegrid',
  ].includes(role) && semanticChildren.length === 0) {
    return elementText(node);
  }
  if (['cell', 'columnheader', 'gridcell', 'row', 'rowheader'].includes(role) && semanticChildren.length === 0 && labelText(node)) {
    return elementText(node);
  }
  if (role === 'separator') {
    const value = elementText(node);
    return value ? quoted(value) : '';
  }
  if (role === 'math') return elementText(node);
  if (role === 'subscript' || role === 'superscript') {
    const value = elementText(node);
    return value ? quoted(value) : '';
  }
  if (role === 'textbox' || role === 'searchbox') {
    const value = normalize(node.value || '');
    if ((node.tagName || '') === 'INPUT' && String(node.getAttribute('type') || '').toLowerCase() === 'color') {
      return value ? quoted(value) : '';
    }
    return value;
  }
  if (role === 'spinbutton' || role === 'slider') {
    const value = normalize(node.value || node.getAttribute('value') || '');
    return value ? quoted(value) : '';
  }
  if (role === 'meter') return normalize(node.innerText || node.textContent || '');
  if (role === 'button' && (node.tagName || '') === 'INPUT' && String(node.getAttribute('type') || '').toLowerCase() === 'image') {
    return normalize(node.value || '');
  }
  if (role === 'button' && referencedLabel(node)) {
    return normalize(ownText(node) || elementText(node));
  }
  if (role === 'status') {
    const value = elementText(node);
    if (!value) return '';
    return (node.tagName || '') === 'OUTPUT' ? quoted(value) : value;
  }
  if (role === 'group' && (node.tagName || '') === 'DETAILS' && !node.open) {
    const summary = node.querySelector('summary');
    return normalize(summary ? summary.innerText || summary.textContent || '' : '');
  }
  if (['article', 'complementary', 'dialog', 'figure', 'generic'].includes(role) && semanticChildren.length === 0) {
    return elementText(node);
  }
  return '';
};
const disabledState = el => {
  const tag = el.tagName || '';
  const nativeDisableable = ['BUTTON', 'INPUT', 'SELECT', 'TEXTAREA', 'OPTION', 'OPTGROUP'].includes(tag);
  if (nativeDisableable && typeof el.matches === 'function' && el.matches(':disabled')) return true;
  const role = roleOf(el);
  if (!role || role === 'none' || role === 'presentation') return false;
  let current = el;
  while (current && typeOf(current) === 1) {
    if (String(current.getAttribute('aria-disabled') || '').toLowerCase() === 'true') return true;
    current = parentOf(current);
  }
  return false;
};
const checkedStateForSnapshot = (node, role) => {
  if (!['checkbox', 'radio', 'option', 'menuitemcheckbox', 'menuitemradio', 'switch', 'treeitem'].includes(role)) return null;
  if ((node.tagName || '') === 'INPUT' && String(node.getAttribute('type') || '').toLowerCase() === 'checkbox' && node.indeterminate) {
    return 'mixed';
  }
  const ariaChecked = String(node.getAttribute('aria-checked') || '').toLowerCase();
  if (ariaChecked === 'mixed') return 'mixed';
  return booleanAttribute(node, 'checked', 'aria-checked');
};
const pressedStateForSnapshot = node => {
  const ariaPressed = String(node.getAttribute('aria-pressed') || '').toLowerCase();
  if (ariaPressed === 'mixed') return 'mixed';
  return booleanAttribute(node, 'pressed', 'aria-pressed');
};
const levelForSnapshot = (node, role) => {
  if (role === 'heading') return headingLevel(node);
  if (!['listitem', 'row', 'treeitem'].includes(role)) return null;
  const raw = String(node.getAttribute('aria-level') || '').trim();
  if (!/^[0-9]+$/.test(raw)) return null;
  const level = Number(raw);
  return level > 0 ? level : null;
};
const stateSuffix = (node, role) => {
  const parts = [];
  const checked = checkedStateForSnapshot(node, role);
  if (checked === 'mixed') parts.push('[checked=mixed]');
  else if (checked === true) parts.push('[checked]');
  if (disabledState(node)) parts.push('[disabled]');
  const expanded = booleanAttribute(node, 'expanded', 'aria-expanded');
  if (expanded === true) parts.push('[expanded]');
  const level = levelForSnapshot(node, role);
  if (level != null && level > 0) parts.push(`[level=${level}]`);
  const selected = booleanAttribute(node, 'selected', 'aria-selected');
  if (selected === true) parts.push('[selected]');
  const pressed = pressedStateForSnapshot(node);
  if (pressed === 'mixed') parts.push('[pressed=mixed]');
  else if (pressed === true) parts.push('[pressed]');
  if (aiMode) {
    refCounter += 1;
    parts.push(`[ref=e${refCounter}]`);
  }
  return parts.length ? ` ${parts.join(' ')}` : '';
};
let ariaOwnedChildrenCache = null;
let ariaOwnerCache = null;
const ensureAriaOwnsCache = node => {
  if (ariaOwnedChildrenCache && ariaOwnerCache) return;
  ariaOwnedChildrenCache = new WeakMap();
  ariaOwnerCache = new WeakMap();
  const doc = (node && node.ownerDocument) || document;
  const owners = Array.from(doc.querySelectorAll ? doc.querySelectorAll('[aria-owns]') : []);
  for (const owner of owners) {
    if (isHiddenForAria(owner)) continue;
    const ids = String(owner.getAttribute('aria-owns') || '').trim().split(/\s+/).filter(Boolean);
    const owned = [];
    const seen = new Set();
    for (const id of ids) {
      const child = doc.getElementById(id);
      if (!child || child.nodeType !== Node.ELEMENT_NODE || child === owner || seen.has(child) || isHiddenForAria(child)) continue;
      seen.add(child);
      if (ariaOwnerCache.has(child)) continue;
      ariaOwnerCache.set(child, owner);
      owned.push(child);
    }
    if (owned.length) ariaOwnedChildrenCache.set(owner, owned);
  }
};
const ariaOwnerFor = node => {
  ensureAriaOwnsCache(node);
  return ariaOwnerCache.get(node) || null;
};
const ariaOwnedChildrenFor = node => {
  ensureAriaOwnsCache(node);
  return (ariaOwnedChildrenCache.get(node) || []).filter(child => !isHiddenForAria(child));
};
const semanticElementChildren = node => {
  const result = Array.from(node.querySelectorAll ? node.querySelectorAll('*') : [])
    .filter(child => {
      const owner = ariaOwnerFor(child);
      return (!owner || owner === node) && roleOf(child) && !isHiddenForAria(child);
    });
  for (const child of ariaOwnedChildrenFor(node)) {
    if (roleOf(child) && !result.includes(child)) result.push(child);
  }
  return result;
};
const appendSnapshotNode = (result, item) => {
  if (!item) return;
  const previous = result[result.length - 1];
  if (
    item.kind === 'text' &&
    previous &&
    previous.kind === 'text' &&
    !item.text.startsWith('/url:') &&
    !item.text.startsWith('/placeholder:') &&
    !previous.text.startsWith('/url:') &&
    !previous.text.startsWith('/placeholder:')
  ) {
    previous.text = normalize(`${previous.text} ${item.text}`);
    return;
  }
  result.push(item);
};
const collectGenericChildren = (node, depth) => {
  const result = [];
  for (const child of Array.from(node.childNodes || [])) {
    if (child.nodeType === Node.TEXT_NODE) {
      const text = normalize(child.textContent);
      if (text) appendSnapshotNode(result, { kind: 'text', text });
      continue;
    }
    if (child.nodeType === Node.ELEMENT_NODE) {
      const owner = ariaOwnerFor(child);
      if (owner && owner !== node) continue;
      for (const item of snapshotNodes(child, depth)) appendSnapshotNode(result, item);
    }
  }
  for (const child of ariaOwnedChildrenFor(node)) {
    if (parentOf(child) === node) continue;
    for (const item of snapshotNodes(child, depth)) appendSnapshotNode(result, item);
  }
  return result;
};
const snapshotNodes = (node, depth) => {
  if (!node || node.nodeType !== 1 || isHiddenForAria(node)) return [];
  if ((node.tagName || '') === 'OPTGROUP' && roleOf(node) == null) return [];
  const role = roleOf(node);
  if (!role) return collectGenericChildren(node, depth);

  const semanticChildren = semanticElementChildren(node);
  const name = nameFor(node, role);
  let value = valueFor(node, role, semanticChildren, name);
  let children = [];
  const terminalRoles = new Set([
    'button', 'heading', 'img', 'checkbox', 'radio', 'textbox', 'searchbox',
    'spinbutton', 'slider', 'progressbar', 'meter', 'status', 'separator',
    'option', 'link', 'cell', 'columnheader', 'gridcell', 'rowheader', 'tab', 'switch',
    'math', 'menuitem', 'menuitemcheckbox', 'menuitemradio', 'tooltip', 'treeitem', 'iframe',
  ]);
  const textSemanticRoles = new Set([
    'blockquote', 'caption', 'code', 'definition', 'deletion', 'emphasis', 'insertion',
    'mark', 'paragraph', 'strong', 'subscript', 'superscript', 'term', 'time',
  ]);
  if ((!terminalRoles.has(role) || (['button', 'link'].includes(role) && semanticChildren.length > 0)) && (maxDepth == null || depth < maxDepth)) {
    children = collectGenericChildren(node, depth + 1);
  }
  const authorChildValue = role === 'link' ? authorLabeledValueFor(node, role, name) : '';
  if (authorChildValue && children.length === 0) {
    children = [{ kind: 'text', text: authorChildValue }];
  }
  const duplicateNameValue = Boolean(name && value && comparableScalar(value) === normalize(name));
  if (duplicateNameValue) value = '';
  const placeholder = node.hasAttribute('placeholder') ? node.getAttribute('placeholder') || '' : '';
  const placeholderName = normalize(placeholder);
  if (role === 'textbox' && placeholderName && name && placeholderName !== name) {
    children = [{ kind: 'text', text: `/placeholder: ${rawScalar(placeholder)}` }];
    if (value) children.push({ kind: 'text', text: value });
    value = '';
  }
  if ((role === 'listitem' || textSemanticRoles.has(role)) && semanticChildren.length === 0) {
    children = [];
  }
  if (role === 'group' && (node.tagName || '') === 'DETAILS' && !node.open) {
    children = [];
  }
  if (role === 'region' && name && semanticChildren.length === 0) children = [];
  if (role === 'row' && semanticChildren.length === 0) children = [];
  if ((value || duplicateNameValue) && [
    'alert', 'alertdialog', 'application', 'article', 'banner', 'combobox',
    'complementary', 'contentinfo', 'dialog', 'directory', 'document', 'feed',
    'figure', 'form', 'generic', 'grid', 'group', 'list', 'listitem', 'log',
    'main', 'marquee', 'navigation', 'note', 'region', 'row', 'rowgroup',
    'scrollbar', 'search', 'table', 'tabpanel', 'timer', 'toolbar', 'treegrid',
    'cell', 'columnheader', 'gridcell', 'rowheader',
  ].includes(role) && semanticChildren.length === 0) {
    children = [];
  }

  let label = role;
  if (name && !textSemanticRoles.has(role)) {
    label += ` ${quotedName(name)}`;
  }
  label += stateSuffix(node, role);
  if (value) {
    label += `: ${yamlScalar(value)}`;
  } else if (textSemanticRoles.has(role) && children.length === 0 && name) {
    label += `: ${yamlScalar(name)}`;
  } else if (children.length > 0) {
    label += ':';
  }
  const result = [{ kind: 'node', label, children }];
  if (role === 'link') {
    if (node.hasAttribute('href')) {
      const href = node.getAttribute('href') || '';
      if (!result[0].label.endsWith(':')) result[0].label += ':';
      result[0].children = [{ kind: 'text', text: `/url: ${yamlEscapeValueIfNeeded(href)}` }, ...result[0].children];
    }
  }
  return result;
};
const render = (nodes, indent = 0) => {
  const lines = [];
  const prefix = '  '.repeat(indent);
  for (const node of nodes) {
    if (node.kind === 'text') {
      const specialText = node.text.startsWith('/url:') || node.text.startsWith('/placeholder:');
      lines.push(`${prefix}- ${specialText ? node.text : `text: ${yamlScalar(node.text)}`}`);
    } else {
      if (node.children && node.children.length) {
        const label = node.label.endsWith(':') ? node.label.slice(0, -1) : node.label;
        lines.push(`${prefix}- ${yamlLabel(label)}:`);
      } else {
        lines.push(`${prefix}- ${yamlLabel(node.label)}`);
      }
      if (node.children && node.children.length) lines.push(...render(node.children, indent + 1));
    }
  }
  return lines;
};
return render(snapshotNodes(el, 0)).join('\n');
});
"#;

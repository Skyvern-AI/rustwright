pub(crate) mod rules;

pub(super) const SNAPSHOT: &str = r#"
const ariaSnapshot = (function(el, maxDepth, aiMode) {
if (!el) throw new Error('No element matches locator');
let refCounter = 0;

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
const quoted = value => JSON.stringify(normalize(value));
const quotedName = value => {
  const normalized = normalize(value);
  return normalized.startsWith('/') && normalized.endsWith('/') ? normalized : JSON.stringify(normalized);
};
const snapshotRole = node => {
  if (['IFRAME','FRAME'].includes(roleTag(node))) return 'iframe';
  const role = locatorRoleOf(node);
  return tables().presentation(role) ? '' : role;
};
const elementText = node => {
  const seen = new WeakSet();
  const read = child => {
    if (seen.has(child) || (child !== node && visited.has(child))) return '';
    seen.add(child);
    if (typeOf(child) === 3) return renderedText(child) ? child.nodeValue : '';
    if (typeOf(child) !== 1 || isHiddenForAria(child)) return '';
    let text = cssContent(child, '::before') || '';
    for (const inner of composedChildren(child)) text += read(inner);
    text += cssContent(child, '::after') || '';
    return child === node || (ariaStyle(child).display === 'inline' && nameOf(child) !== 'BR') ? text : ' ' + text + ' ';
  };
  return normalize(read(node) || (roleTag(node) === 'INPUT' && controlValue(node)) || '');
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
  if (!name || !nameInfo(node).source) return '';
  const tag = roleTag(node);
  const type = String(attrOf(node, 'type') || '').toLowerCase();
  if (tag === 'INPUT') {
    if (role !== 'button' || !['button', 'submit', 'reset', 'image'].includes(type)) return '';
  }
  const value = elementText(node);
  return value && normalize(value) !== normalize(name) ? value : '';
};
const valueFor = (node, role, semanticChildren, name) => {
  if (role === 'document' && roleTag(node) === 'HTML') return '';
  if (role !== 'link' && (role === 'listitem' || tables().fromContent.includes(role))) {
    const authorValue = authorLabeledValueFor(node, role, name);
    if (authorValue) return authorValue;
  }
  if (['blockquote', 'caption', 'code', 'definition', 'deletion', 'emphasis', 'insertion', 'mark', 'paragraph', 'search', 'strong', 'term', 'time'].includes(role)) {
    return !semanticChildren ? elementText(node) : '';
  }
  if ([
    'alert', 'alertdialog', 'application', 'banner', 'combobox', 'contentinfo',
    'directory', 'document', 'feed', 'form', 'grid', 'group', 'list',
    'listitem', 'log', 'main', 'marquee', 'navigation', 'note', 'region',
    'rowgroup', 'scrollbar', 'table', 'tabpanel', 'timer', 'toolbar',
    'treegrid',
  ].includes(role) && !semanticChildren) {
    return elementText(node);
  }
  if (['cell', 'columnheader', 'gridcell', 'row', 'rowheader'].includes(role) && !semanticChildren && nameInfo(node).source) {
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
    const value = normalize(controlValue(node) || '');
    if (roleTag(node) === 'INPUT' && String(attrOf(node, 'type') || '').toLowerCase() === 'color') {
      return value ? quoted(value) : '';
    }
    return value;
  }
  if (role === 'spinbutton' || role === 'slider') {
    const value = normalize(controlValue(node) || controlValue(node, true) || '');
    return value ? quoted(value) : '';
  }
  if (role === 'meter') return elementText(node);
  if (role === 'button' && roleTag(node) === 'INPUT' && String(attrOf(node, 'type') || '').toLowerCase() === 'image') {
    return normalize(controlValue(node) || '');
  }
  if (role === 'status') {
    const value = elementText(node);
    if (!value) return '';
    return roleTag(node) === 'OUTPUT' ? quoted(value) : value;
  }
  if (['article', 'complementary', 'dialog', 'figure', 'generic'].includes(role) && !semanticChildren) {
    return elementText(node);
  }
  return '';
};
const stateSuffix = (node, role) => {
  const parts = [];
  for (const [key, read] of Object.entries(states)) {
    if (!supportsState(key, role)) continue;
    const value = read(node);
    if (value) parts.push('[' + key + (value === true ? '' : '=' + value) + ']');
  }
  if (aiMode) {
    refCounter += 1;
    parts.push(`[ref=e${refCounter}]`);
  }
  return parts.length ? ` ${parts.join(' ')}` : '';
};
const visited = new WeakSet();
const hasSemanticChild = node => {
  const seen = new WeakSet([node]), pending = [node];
  while (pending.length) {
    const parent = pending.pop();
    for (const child of composedChildren(parent)) {
      if (typeOf(child) !== 1 || seen.has(child) || visited.has(child) || isHiddenForAria(child)) continue;
      if (snapshotRole(child)) return true;
      seen.add(child);
      pending.push(child);
    }
  }
  return false;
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
  const textPart = value => {
    const text = normalize(value);
    if (text) appendSnapshotNode(result, { kind: 'text', text });
  };
  textPart(cssContent(node, '::before'));
  for (const child of composedChildren(node)) {
    if (typeOf(child) === 3 && renderedText(child)) textPart(child.nodeValue);
    if (typeOf(child) === 1) {
      for (const item of snapshotNodes(child, depth)) appendSnapshotNode(result, item);
    }
  }
  textPart(cssContent(node, '::after'));
  return result;
};
const terminalRoles = [
  'img', 'textbox', 'searchbox', 'spinbutton', 'slider', 'progressbar', 'meter',
  'status', 'separator', 'math', 'iframe',
];
const textSemanticRoles = [
  'blockquote', 'caption', 'code', 'definition', 'deletion', 'emphasis', 'insertion',
  'mark', 'paragraph', 'strong', 'subscript', 'superscript', 'term', 'time',
];
const snapshotNodes = (node, depth) => {
  if (!node || typeOf(node) !== 1 || visited.has(node) || isHiddenForAria(node)) return [];
  visited.add(node);
  const role = snapshotRole(node);
  if (!role) return collectGenericChildren(node, depth);

  const semanticChildren = hasSemanticChild(node);
  const name = role === 'iframe' ? '' : normalize(nameInfo(node, false, aiMode).text);
  let value = valueFor(node, role, semanticChildren, name);
  // A partial name cannot serve as a stable reference fingerprint.
  if (snapshotOptions?.remaining < 0) return [];
  let children = [];
  const terminal = terminalRoles.includes(role) || (role !== 'row' && tables().fromContent.includes(role));
  if ((!terminal || (['button', 'link'].includes(role) && semanticChildren)) && (maxDepth == null || depth < maxDepth)) {
    children = collectGenericChildren(node, depth + 1);
  }
  if (role === 'link' && !children.length) {
    const text = authorLabeledValueFor(node, role, name);
    if (text) children = [{ kind: 'text', text }];
  }
  const duplicateNameValue = Boolean(name && value && comparableScalar(value) === normalize(name));
  if (duplicateNameValue) value = '';
  const placeholder = hasAttr(node, 'placeholder') ? attrOf(node, 'placeholder') || '' : '';
  const placeholderName = normalize(placeholder);
  if (role === 'textbox' && placeholderName && name && placeholderName !== name) {
    children = [{ kind: 'text', text: `/placeholder: ${rawScalar(placeholder)}` }];
    if (value) children.push({ kind: 'text', text: value });
    value = '';
  }
  if ((role === 'listitem' || textSemanticRoles.includes(role)) && !semanticChildren) {
    children = [];
  }
  if (role === 'group' && roleTag(node) === 'DETAILS' && !node.open && !semanticChildren) {
    children = [];
  }
  if (role === 'region' && name && !semanticChildren) children = [];
  if (role === 'row' && !semanticChildren) children = [];
  if ((value || duplicateNameValue) && [
    'alert', 'alertdialog', 'application', 'article', 'banner', 'combobox',
    'complementary', 'contentinfo', 'dialog', 'directory', 'document', 'feed',
    'figure', 'form', 'generic', 'grid', 'group', 'list', 'listitem', 'log',
    'main', 'marquee', 'navigation', 'note', 'region', 'row', 'rowgroup',
    'scrollbar', 'search', 'table', 'tabpanel', 'timer', 'toolbar', 'treegrid',
    'cell', 'columnheader', 'gridcell', 'rowheader',
  ].includes(role) && !semanticChildren) {
    children = [];
  }

  let label = role;
  if (name && !textSemanticRoles.includes(role)) {
    label += ` ${quotedName(name)}`;
  }
  label += stateSuffix(node, role);
  if (value) {
    label += `: ${yamlScalar(value)}`;
  } else if (textSemanticRoles.includes(role) && children.length === 0 && name) {
    label += `: ${yamlScalar(name)}`;
  } else if (children.length > 0) {
    label += ':';
  }
  const result = [{ kind: 'node', label, children }];
  if (role === 'link') {
    if (hasAttr(node, 'href')) {
      const href = attrOf(node, 'href') || '';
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

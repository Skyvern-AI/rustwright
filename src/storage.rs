const HELPERS: &str = r#"
const requestToPromise = request => new Promise((resolve, reject) => {
  request.onsuccess = () => resolve(request.result);
  request.onerror = () => reject(request.error);
});
const transactionDone = transaction => new Promise((resolve, reject) => {
  transaction.oncomplete = () => resolve();
  transaction.onerror = () => reject(transaction.error);
  transaction.onabort = () => reject(transaction.error);
});
const types = new Map([
  ['i8', Int8Array], ['ui8', Uint8Array], ['ui8c', Uint8ClampedArray],
  ['i16', Int16Array], ['ui16', Uint16Array], ['i32', Int32Array], ['ui32', Uint32Array],
  ['f32', Float32Array], ['f64', Float64Array], ['bi64', BigInt64Array], ['bui64', BigUint64Array],
]);
"#;

pub(super) fn snapshot() -> String {
    ["async () => {", HELPERS, SNAPSHOT].concat()
}

pub(super) fn restore() -> String {
    ["async databases => {", HELPERS, RESTORE].concat()
}

const SNAPSHOT: &str = r#"
const write = (record, field, value) => {
  let simple = true;
  const seen = new Map();
  const encode = item => {
    if (item === null) return { v: 'null' };
    if (typeof item === 'number' && (!Number.isFinite(item) || Object.is(item, -0))) {
      simple = false;
      return { v: Object.is(item, -0) ? '-0' : String(item) };
    }
    if (['string', 'boolean', 'number'].includes(typeof item)) return item;
    if (Array.isArray(item) || item?.constructor === Object) {
      if (seen.has(item)) {
        simple = false;
        return { ref: seen.get(item) };
      }
      seen.set(item, seen.size + 1);
      if (Array.isArray(item)) return ['a', ...item.map(encode)];
      const entries = ['o'];
      for (const [key, child] of Object.entries(item)) entries.push(key, encode(child));
      return entries;
    }
    simple = false;
    if (item === undefined) return { v: 'undefined' };
    if (item instanceof Date) return { d: item.toISOString() };
    if (typeof item === 'bigint') return { bi: String(item) };
    if (item instanceof ArrayBuffer || ArrayBuffer.isView(item)) {
      const bytes = item instanceof ArrayBuffer ? new Uint8Array(item) :
          new Uint8Array(item.buffer, item.byteOffset, item.byteLength);
      const b = bytes.toBase64 ? bytes.toBase64() : btoa(Array.from(bytes, x => String.fromCharCode(x)).join(''));
      for (const [k, ctor] of types) if (item instanceof ctor) return { ta: { k, b } };
      return { ab: { b } };
    }
    return item;
  };
  const encoded = encode(value);
  if (simple) record[field] = value;
  else record[field + 'Encoded'] = encoded;
};
const keyPathPayload = keyPath => {
  if (Array.isArray(keyPath)) return { keyPathArray: keyPath.map(String) };
  if (keyPath !== null && keyPath !== undefined) return { keyPath: String(keyPath) };
  return {};
};
if (!('indexedDB' in globalThis) || typeof indexedDB.databases !== 'function') return [];
const databases = await indexedDB.databases();
const result = [];
for (const info of databases) {
  if (!info || !info.name) continue;
  const openRequest = indexedDB.open(info.name);
  const db = await requestToPromise(openRequest);
  try {
    const stores = [];
    for (const storeName of Array.from(db.objectStoreNames)) {
      const transaction = db.transaction(storeName, 'readonly');
      const done = transactionDone(transaction);
      const store = transaction.objectStore(storeName);
      const storePayload = {
        name: store.name,
        autoIncrement: store.autoIncrement,
        indexes: Array.from(store.indexNames).map(indexName => {
          const index = store.index(indexName);
          return {
            name: index.name,
            unique: index.unique,
            multiEntry: index.multiEntry,
            ...keyPathPayload(index.keyPath)
          };
        }),
        records: []
      };
      Object.assign(storePayload, keyPathPayload(store.keyPath));
      const values = await requestToPromise(store.getAll());
      const keys = await requestToPromise(store.getAllKeys());
      await done;
      for (let index = 0; index < values.length; index++) {
        const record = {};
        write(record, 'value', values[index]);
        if (store.keyPath == null) write(record, 'key', keys[index]);
        storePayload.records.push(record);
      }
      stores.push(storePayload);
    }
    result.push({ name: db.name, version: db.version, stores });
  } finally {
    db.close();
  }
}
return result;
}"#;

const RESTORE: &str = r#"
const read = (record, field) => {
  if (field in record) return record[field];
  const refs = [];
  const decode = item => {
    if (item == null || typeof item !== 'object') return item;
    if ('ref' in item) return refs[item.ref - 1];
    if ('v' in item) return item.v === 'null' ? null : item.v === 'undefined' ? undefined : Number(item.v);
    if ('d' in item) return new Date(item.d);
    if ('bi' in item) return BigInt(item.bi);
    if (item.ta || item.ab) {
      const bytes = Uint8Array.from(atob((item.ta || item.ab).b), ch => ch.charCodeAt(0));
      return item.ta ? new (types.get(item.ta.k))(bytes.buffer) : bytes.buffer;
    }
    if (!Array.isArray(item)) return item;
    const result = item[0] === 'a' ? [] : Object.create(null);
    refs.push(result);
    if (Array.isArray(result)) {
      for (let i = 1; i < item.length; i++) result.push(decode(item[i]));
    } else {
      for (let i = 1; i < item.length; i += 2) result[item[i]] = decode(item[i + 1]);
    }
    return result;
  };
  return decode(record[field + 'Encoded']);
};
const keyPathFromPayload = payload => {
  if (Array.isArray(payload.keyPathArray)) return payload.keyPathArray.map(String);
  if ('keyPath' in payload) return payload.keyPath;
  return undefined;
};
if (!('indexedDB' in globalThis) || !Array.isArray(databases)) return;
for (const database of databases) {
  if (!database || !database.name) continue;
  await requestToPromise(indexedDB.deleteDatabase(String(database.name)));
  const version = Math.max(1, Number(database.version || 1));
  const openRequest = indexedDB.open(String(database.name), version);
  openRequest.onupgradeneeded = () => {
    const db = openRequest.result;
    for (const storePayload of database.stores || []) {
      if (!storePayload || !storePayload.name || db.objectStoreNames.contains(String(storePayload.name))) continue;
      const options = { autoIncrement: !!storePayload.autoIncrement };
      const keyPath = keyPathFromPayload(storePayload);
      if (keyPath !== undefined) options.keyPath = keyPath;
      const store = db.createObjectStore(String(storePayload.name), options);
      for (const indexPayload of storePayload.indexes || []) {
        if (!indexPayload || !indexPayload.name) continue;
        const indexKeyPath = keyPathFromPayload(indexPayload);
        if (indexKeyPath === undefined) continue;
        store.createIndex(String(indexPayload.name), indexKeyPath, {
          unique: !!indexPayload.unique,
          multiEntry: !!indexPayload.multiEntry
        });
      }
    }
  };
  const db = await requestToPromise(openRequest);
  if (!db) continue;
  try {
    const storeNames = (database.stores || [])
      .map(store => store && store.name ? String(store.name) : '')
      .filter(name => name && db.objectStoreNames.contains(name));
    if (!storeNames.length) continue;
    const transaction = db.transaction(storeNames, 'readwrite');
    const done = transactionDone(transaction);
    for (const storePayload of database.stores || []) {
      if (!storePayload || !storePayload.name || !db.objectStoreNames.contains(String(storePayload.name))) continue;
      const store = transaction.objectStore(String(storePayload.name));
      for (const record of storePayload.records || []) {
        if (!record || !('value' in record || 'valueEncoded' in record)) continue;
        const value = read(record, 'value');
        if ('key' in record || 'keyEncoded' in record) store.put(value, read(record, 'key'));
        else store.put(value);
      }
    }
    await done;
  } finally {
    db.close();
  }
}
}"#;

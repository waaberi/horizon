// A single descriptor table for the process. A File can cross thread boundaries
// in Rust; cursors, renames and descriptors must refer to the same objects.
import { recentFiles } from './cache.js';

const AGAIN = 6, BADF = 8, EXIST = 20, FBIG = 22, INVAL = 28, IO = 29, ISDIR = 31, NOENT = 44,
  NOTDIR = 54, NOTEMPTY = 55, ROFS = 69, NOTCAPABLE = 76;
const CHARACTER = 2, DIRECTORY = 3, FILE = 4;
const CREATE = 1, OPEN_DIR = 2, EXCLUSIVE = 4, TRUNCATE = 8;
const READ = 2n, WRITE = 64n, ALL_RIGHTS = (1n << 28n) - 1n;
const encoder = new TextEncoder();
const decoder = new TextDecoder('utf-8', { fatal: true });
export const PAGE = 65536;

export function storageErrno(error) {
  return error.name === 'QuotaExceededError' ? 51 : IO; // NOSPC or IO
}

export function mount({ memory, assets, stored, readFile, changed, flush, download, worldOpen }) {
  let inode = 0n, nextFd = 4, lastSessionClose;
  const fds = new Map();
  const sessions = new Map();
  const now = () => BigInt(Date.now()) * 1000000n;
  function create(parent, name, type, bytes, mtime = now()) {
    const file = {
      name, parent, type, inode: ++inode, mtime,
      children: type === DIRECTORY ? new Map() : null,
      bytes, size: bytes?.length ?? 0, opens: 0,
    };
    parent?.children.set(name, file);
    return file;
  }
  const root = create(null, '', DIRECTORY);
  const game = create(root, 'game', DIRECTORY);
  const resources = create(root, 'resources', DIRECTORY);
  create(root, 'tmp', DIRECTORY);
  for (let fd = 0; fd <= 2; fd++) {
    fds.set(fd, { file: create(null, '', CHARACTER), rights: fd ? WRITE : READ, flags: 0 });
  }
  fds.set(3, { file: root, rights: ALL_RIGHTS, flags: 0 });
  function install(base, path, bytes, mtime) {
    const parts = path.split('/');
    const name = parts.pop();
    let parent = base;
    for (const part of parts) {
      if (!part || part === '.' || part === '..') throw Error('Invalid path ' + path);
      parent = parent.children.get(part) ?? create(parent, part, DIRECTORY, null, mtime);
    }
    if (!name || name === '.' || name === '..') throw Error('Invalid path ' + path);
    if (bytes) return create(parent, name, FILE, bytes, mtime);
    if (!parent.children.has(name)) create(parent, name, DIRECTORY, null, mtime);
  }
  const index = [];
  for (const [name, bytes] of assets) {
    const path = name.replace(/^(?:\/resources\/|\/)/, '');
    const file = install(resources, path, bytes, 0n);
    if (bytes.read) {
      file.media = bytes;
      file.read = bytes.read;
    }
    index.push([path, bytes.byteOffset ?? null, bytes.length]);
  }
  for (const record of stored) {
    const { path, bytes, mtime, size } = record;
    const file = install(game, path, bytes, mtime);
    if (size > bytes?.length) {
      file.size = size;
      file.savedPath = path;
      file.read = () => readFile(record);
    }
  }

  // Only clean, closed files can lose their tail. Opening, changing, or
  // renaming a file takes it out of the idle set before its bytes can change.
  const idle = recentFiles(file => {
    file.bytes = file.bytes.slice(0, PAGE);
    const record = { path: file.savedPath, bytes: file.bytes, size: file.size };
    file.read = () => readFile(record);
  });
  function park(file) {
    // A sound can be a small view of a much larger download. Only its open
    // descriptors need the view. The media cache owns the whole group.
    if (file.media) {
      file.bytes = file.media;
      file.read = file.media.read;
      return;
    }
    if (!file.savedPath || file.opens || file.read || file.loading) return;
    if (file.size <= PAGE) {
      // A truncate can leave the previous large allocation behind.
      if (file.bytes.byteLength > PAGE) file.bytes = file.bytes.slice(0, file.size);
      return;
    }
    idle.keep(file, file.bytes.byteLength);
  }
  function persisted(path, file) {
    if (!file.parent || file.children) return;
    file.savedPath = path;
    park(file);
  }

  // Concurrent opens share one read. Resolve the path again afterwards
  // since another thread can unlink or replace it in the meantime.
  function load(file) {
    return file.loading ??= file.read().then(bytes => {
      file.bytes = bytes;
      file.read = null;
    }).finally(() => { file.loading = null; });
  }
  function loadTree(file, pending) {
    if (file.read) pending.push(load(file));
    if (file.children) for (const child of file.children.values()) loadTree(child, pending);
  }

  // An unlinked open file is still readable, but no longer has a saved name.
  function save(file, removed = false, range) {
    if (!file.parent) return;
    if (file.staged) {
      if (removed) file.staged = false;
      return;
    }
    idle.remove(file);
    file.savedPath = undefined;
    let path = file.name;
    for (let dir = file.parent; dir !== game; dir = dir.parent) {
      if (!dir.parent) return;
      path = dir.name + '/' + path;
    }
    changed(path, removed ? null : file, range);
  }
  function saveTree(file, removed) {
    save(file, removed);
    if (file.children) for (const child of file.children.values()) saveTree(child, removed);
  }
  function writable(file) {
    for (let dir = file; dir; dir = dir.parent) {
      if (dir === resources) throw ROFS;
    }
  }
  function handle(fd) {
    const result = fds.get(fd);
    if (!result) throw BADF;
    return result;
  }
  let view, bytes;
  const u32 = (p, value) => view.setUint32(p >>> 0, value, true);
  const u64 = (p, value) => view.setBigUint64(p >>> 0, BigInt(value), true);
  function lookup(fd, ptr, len) {
    let dir = handle(fd).file;
    const text = decoder.decode(bytes.slice(ptr, ptr + len));
    if (!text) throw NOENT;
    if (text.startsWith('/')) throw NOTCAPABLE;
    const parts = text.split('/');
    for (let i = 0; i < parts.length; i++) {
      if (!dir.children) throw NOTDIR;
      const part = parts[i];
      if (!part || part === '.') continue;
      if (part === '..') {
        if (dir === handle(fd).file) throw NOTCAPABLE;
        dir = dir.parent;
        continue;
      }
      const file = dir.children.get(part);
      if (i === parts.length - 1) return { dir, name: part, file };
      if (!file) throw NOENT;
      dir = file;
    }
    return { file: dir, dir: dir.parent, name: dir.name };
  }
  function required(file) {
    if (!file) throw NOENT;
    return file;
  }
  function stat(file, p) {
    u64(p, 1);
    u64(p + 8, file.inode);
    u64(p + 16, file.type);
    u64(p + 24, 1);
    u64(p + 32, file.size);
    for (const pos of [40, 48, 56]) u64(p + pos, file.mtime);
  }
  function touch(file, time = now(), range) {
    writable(file);
    file.mtime = time;
    save(file, false, range);
  }
  function resize(file, size) {
    if (file.children) throw ISDIR;
    if (!Number.isSafeInteger(size) || size < 0 || size > 0xffffffff) throw FBIG;
    writable(file);
    if (file.bytes.length < size) {
      // Region files grow one record at a time. Reallocate geometrically.
      const grown = new Uint8Array(Math.max(size, file.size + (file.size >>> 1)));
      grown.set(file.bytes.subarray(0, file.size));
      file.bytes = grown;
    } else if (file.size < size) {
      file.bytes.fill(0, file.size, size);
    }
    file.size = size;
  }
  function io(fd, ptr, count, result, write, offset) {
    const desc = handle(fd);
    const { file, flags, rights } = desc;
    if (file.children) throw ISDIR;
    if (!(rights & (write ? WRITE : READ))) throw BADF;
    if (file.type === CHARACTER) return u32(result, 0);
    let cursor = offset === undefined ? desc.pos : Number(offset);
    if (write && (flags & 1)) cursor = file.size;
    const start = cursor, oldSize = file.size;
    for (let i = 0; i < count; i++, ptr += 8) {
      const p = view.getUint32(ptr, true), n = view.getUint32(ptr + 4, true);
      if (write) {
        if (!n) continue;
        if (cursor + n > file.size) resize(file, cursor + n);
        file.bytes.set(bytes.subarray(p, p + n), cursor);
        cursor += n;
      } else {
        if (cursor >= file.size) break;
        const end = Math.min(cursor + n, file.size);
        bytes.set(file.bytes.subarray(cursor, end), p);
        cursor = end;
      }
    }
    if (offset === undefined) desc.pos = cursor;
    u32(result, cursor - start);
    if (write && cursor !== start) {
      touch(file, now(), [Math.min(start, oldSize), cursor]);
      if (flags & (2 | 16)) return sync(fd);
    }
  }
  function remove(fd, p, n, directory) {
    const { file } = lookup(fd, p, n);
    required(file);
    if (!file.parent || file === game) throw NOTCAPABLE;
    writable(file);
    if (!!file.children !== directory) throw directory ? NOTDIR : ISDIR;
    if (file.children?.size) throw NOTEMPTY;
    save(file, true);
    file.parent.children.delete(file.name);
    file.parent = null;
  }
  function setTimes(file, modified, flags) {
    if (flags & 12) touch(file, flags & 8 ? now() : modified, [0, 0]);
  }
  function isBackup({ parent, name }) {
    return parent?.parent === game && parent.name === 'backups' && name.endsWith('.zip');
  }
  function publish(file) {
    file.staged = false;
    save(file);
  }
  function sync(fd) {
    const { file } = handle(fd);
    if (!file.staged) return flush();
    // The backup writer offers the download before syncing. Let it handle
    // an unsuccessful local copy without stopping the game.
    publish(file);
    return flush().catch(storageErrno);
  }
  const ops = {
    // All workers share this descriptor table. Lock the file itself so a
    // rename or the close of a different descriptor can't release the lock.
    session_lock(fd, probe) {
      const { file, rights } = handle(fd);
      if (!(rights & WRITE) || file.children) throw BADF;
      if (sessions.has(file)) throw AGAIN;
      if (!probe) {
        sessions.set(file, fd);
        if (sessions.size === 1) worldOpen(true);
      }
    },
    // Only offer completed player exports. Keep large archives out of the
    // WASM heap and never expose the game's resource directory as a download.
    download(fd) {
      const { file, rights } = handle(fd);
      const { name, parent } = file;
      if (!(rights & READ) || file.children || parent?.parent !== game) throw NOTCAPABLE;
      const type = isBackup(file) ? 'application/zip' :
        parent.name === 'screenshots' && name.endsWith('.png') ? 'image/png' : null;
      if (!type) throw NOTCAPABLE;
      download(new File([file.bytes.subarray(0, file.size)], name, { type }));
    },
    fd_prestat_get(fd, p) {
      if (fd !== 3) throw BADF;
      u32(p, 0);
      u32(p + 4, 1);
    },
    fd_prestat_dir_name(fd, p, len) {
      if (fd !== 3 || len < 1) throw BADF;
      bytes[p] = 47; // /
    },
    fd_fdstat_get(fd, p) {
      const { file, rights, flags } = handle(fd);
      u64(p, file.type | flags << 16);
      u64(p + 8, rights);
      u64(p + 16, file.children ? ALL_RIGHTS : 0n);
    },
    fd_fdstat_set_flags(fd, flags) { handle(fd).flags = flags; },
    fd_filestat_get(fd, p) { stat(handle(fd).file, p); },
    fd_filestat_set_times(fd, _at, mt, flags) { setTimes(handle(fd).file, mt, flags); },
    fd_filestat_set_size(fd, length) {
      const { file, rights } = handle(fd);
      if (!(rights & WRITE)) throw BADF;
      resize(file, Number(length));
      touch(file);
    },
    fd_advise(fd) { handle(fd); },
    fd_allocate(fd, offset, length) {
      const { file, rights } = handle(fd);
      if (!(rights & WRITE)) throw BADF;
      if (offset + length > file.size) {
        resize(file, Number(offset + length));
        touch(file);
      }
    },
    fd_sync: sync,
    fd_datasync: sync,
    fd_close(fd) {
      const { file, rights } = handle(fd);
      fds.delete(fd);
      if (file.opens && --file.opens === 0) {
        if (file.staged) publish(file);
        park(file);
      }
      if (sessions.get(file) === fd) {
        sessions.delete(file);
        // Another world can close while this save is still in IndexedDB.
        // Only its own final flush can dismiss the warning.
        lastSessionClose = fd;
        return flush().then(() => {
          if (!sessions.size && lastSessionClose === fd) worldOpen(false);
          return 0;
        });
      }
      // While playing, the tutorial writes settings on the render thread.
      // Let the normal checkpoint save them with the world. Closing its lock
      // above still waits for the final save. Outside a world, fs::write is
      // the last barrier before a reload can discard settings or the profile.
      if (!sessions.size && file.parent === game && (rights & WRITE)) return flush();
    },
    fd_read: (fd, p, n, result) => io(fd, p, n, result, false),
    fd_write: (fd, p, n, result) => io(fd, p, n, result, true),
    fd_pread: (fd, p, n, offset, result) => io(fd, p, n, result, false, offset),
    fd_pwrite: (fd, p, n, offset, result) => io(fd, p, n, result, true, offset),
    fd_seek(fd, offset, whence, result) {
      const desc = handle(fd);
      const pos = [0, desc.pos, desc.file.size][whence] + Number(offset);
      if (!Number.isSafeInteger(pos) || pos < 0) throw INVAL;
      desc.pos = pos;
      u64(result, pos);
    },
    fd_tell(fd, result) { u64(result, handle(fd).pos); },
    fd_readdir(fd, p, length, cookie, result) {
      const desc = handle(fd);
      if (!desc.file.children) throw NOTDIR;
      if (!cookie || !desc.entries) desc.entries = Array.from(desc.file.children);
      const end = p + length, base = p;
      for (let i = Number(cookie); i < desc.entries.length && p < end; i++) {
        const [name, file] = desc.entries[i];
        if (end - p < 24) {
          // A short trailing entry signals libc to retry with the same cookie.
          p = end;
          break;
        }
        const encoded = encoder.encode(name);
        u64(p, i + 1);
        u64(p + 8, file.inode);
        u32(p + 16, encoded.length);
        u32(p + 20, file.type);
        p += 24;
        const part = encoded.subarray(0, end - p);
        bytes.set(part, p);
        p += part.length;
      }
      u32(result, p - base);
    },
    path_create_directory(fd, p, len) {
      const { dir, name, file } = lookup(fd, p, len);
      if (file) throw EXIST;
      writable(dir);
      save(create(dir, name, DIRECTORY));
    },
    path_open(fd, _flags, p, len, oflags, rights, _inherit, flags, result) {
      let { dir, name, file } = lookup(fd, p, len);
      if (!file) {
        if (!(oflags & CREATE) || (oflags & OPEN_DIR)) throw NOENT;
        writable(dir);
        file = create(dir, name, FILE, new Uint8Array());
        // A world ZIP can take many checkpoints to write. Keep it out of
        // IndexedDB until the writer has offered the download and synced.
        if (isBackup(file)) file.staged = true;
        save(file);
      } else if ((oflags & CREATE) && (oflags & EXCLUSIVE)) throw EXIST;
      if ((oflags & OPEN_DIR) && !file.children) throw NOTDIR;
      if ((rights & WRITE) || (oflags & TRUNCATE)) {
        if (file.children) throw ISDIR;
        writable(file);
      }
      // Discard an unloaded tail on replacement. Join an in-flight read so
      // its result cannot overwrite bytes written after the truncate.
      if ((oflags & TRUNCATE) && !file.loading) file.read = null;
      if (file.read) return load(file).then(() => invoke('path_open', [...arguments]), error => {
        // A missing optional asset can be retried on the next open.
        if (file.media) return IO;
        throw error;
      });
      idle.remove(file);
      if (oflags & TRUNCATE) {
        resize(file, 0);
        touch(file);
      }
      const opened = nextFd++;
      file.opens++;
      fds.set(opened, { file, flags, pos: 0, rights });
      u32(result, opened);
    },
    path_filestat_get(fd, _flags, p, n, result) {
      stat(required(lookup(fd, p, n).file), result);
    },
    path_filestat_set_times(fd, _flags, p, n, _at, mt, flags) {
      setTimes(required(lookup(fd, p, n).file), mt, flags);
    },
    path_readlink(fd, p, n) {
      required(lookup(fd, p, n).file);
      throw INVAL; // No links in the browser filesystem.
    },
    path_unlink_file: (fd, p, n) => remove(fd, p, n, false),
    path_remove_directory: (fd, p, n) => remove(fd, p, n, true),
    path_rename(fd, p, n, toFd, toP, toN) {
      const file = required(lookup(fd, p, n).file);
      const { dir, name, file: old } = lookup(toFd, toP, toN);
      if (old === file) return;
      if (!file.parent || !dir || file === game || old === game) throw NOTCAPABLE;
      writable(file);
      writable(dir);
      for (let parent = dir; parent; parent = parent.parent) {
        if (parent === file) throw INVAL;
      }
      if (old) {
        if (!!file.children !== !!old.children) throw file.children ? NOTDIR : ISDIR;
        if (old.children?.size) throw NOTEMPTY;
        writable(old);
      }
      // A rename writes the complete tree under new IndexedDB keys.
      const pending = [];
      loadTree(file, pending);
      if (pending.length) return Promise.all(pending).then(() => invoke('path_rename', [...arguments]));
      if (old) {
        idle.remove(old);
        old.parent = null;
        old.savedPath = undefined;
      }
      saveTree(file, true);
      file.parent.children.delete(file.name);
      dir.children.set(name, file);
      file.parent = dir;
      file.name = name;
      saveTree(file, false);
    },
  };
  function invoke(op, params) {
    if (view?.buffer !== memory.buffer) {
      view = new DataView(memory.buffer);
      bytes = new Uint8Array(view.buffer);
    }
    try {
      return ops[op](...params.map(n => typeof n === 'bigint' ? n : n >>> 0)) ?? 0;
    } catch (error) {
      if (typeof error === 'number') return error;
      throw error;
    }
  }
  return { invoke, index, persisted };
}

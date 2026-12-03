// A file goes up the way upstream's Dropzone sends it (database/import.blade.php): 10 MB chunks with the `dz…`
// fields and one `upload_id`, so the server puts the pieces together. Used by a database's Import Backup and by the
// Import of a database host.

export const CHUNK_SIZE = 10_000_000;

/** A random UUID, also where `crypto.randomUUID` is missing (a page served over plain HTTP). */
export function uploadId(): string {
  if (typeof crypto.randomUUID === 'function') return crypto.randomUUID();
  const b = crypto.getRandomValues(new Uint8Array(16));
  b[6] = (b[6] & 0x0f) | 0x40;
  b[8] = (b[8] & 0x3f) | 0x80;
  const h = Array.from(b, (x) => x.toString(16).padStart(2, '0')).join('');
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
}

/**
 * Sends `file` chunk by chunk through `send` and reports the share sent after each one. Answers with the upload's id
 * and what the server said to the last chunk. Aborting `signal` stops before the next chunk and is passed to `send`.
 */
export async function uploadInChunks<T>(
  file: File,
  send: (form: FormData, signal?: AbortSignal) => Promise<T>,
  progress?: (percent: number) => void,
  signal?: AbortSignal,
): Promise<{ id: string; last: T }> {
  const id = uploadId();
  const count = Math.max(1, Math.ceil(file.size / CHUNK_SIZE));
  let last: T | undefined;
  for (let index = 0; index < count; index++) {
    signal?.throwIfAborted();
    const form = new FormData();
    form.append('upload_id', id);
    form.append('dzchunkindex', String(index));
    form.append('dztotalchunkcount', String(count));
    form.append('dztotalfilesize', String(file.size));
    form.append('dzTotalFilesize', String(file.size));
    form.append('file', file.slice(index * CHUNK_SIZE, (index + 1) * CHUNK_SIZE), file.name);
    last = await send(form, signal);
    progress?.(Math.round(((index + 1) / count) * 100));
  }
  // `count` is at least 1, so the loop ran.
  return { id, last: last as T };
}

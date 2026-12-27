// Browser half of the wgpu custom backend. The game worker owns the device,
// canvas and GPU handles. Releasing a final Arc on a helper worker is allowed
// when its host forwards the ID back to the game worker.
// Green has the same offset in RGBA and BGRA. A working canvas can read
// back as (0, 254, 0) in Helium, so allow one step per channel.
function showsGreen(source) {
  const check = new OffscreenCanvas(1, 1).getContext("2d", { willReadFrequently: true });
  check.drawImage(source, 0, 0);
  const [r, g, b] = check.getImageData(0, 0, 1, 1).data;
  return r <= 1 && g >= 254 && b <= 1;
}

// Accelerated 2D can also present black. Only request a CPU-backed canvas
// when the browser can't copy a pixel between canvases.
export function copyContext(canvas) {
  let readable = false;
  try {
    const probe = new OffscreenCanvas(1, 1).getContext("2d", { alpha: false });
    probe.fillStyle = "#0f0";
    probe.fillRect(0, 0, 1, 1);
    readable = showsGreen(probe.canvas);
  } catch {
    // A browser without OffscreenCanvas can still display frame copies.
  }
  return canvas.getContext("2d", { alpha: false, willReadFrequently: !readable });
}

// On Linux, importing a canvas across GPUs can lose the device or present
// black. Test the actual backing size on a disposable device before handing
// the real canvas to the worker.
async function canPresent(adapter, { width, height }) {
  let device, image;
  try {
    device = await adapter.requestDevice();
    const canvas = new OffscreenCanvas(width, height);
    const context = canvas.getContext("webgpu");
    context.configure({
      device, format: navigator.gpu.getPreferredCanvasFormat(),
      usage: GPUTextureUsage.COPY_DST | GPUTextureUsage.RENDER_ATTACHMENT,
    });
    device.queue.writeTexture(
      { texture: context.getCurrentTexture() }, new Uint8Array([0, 255, 0, 255]), {}, [1, 1],
    );
    image = canvas.transferToImageBitmap();
    return showsGreen(image);
  } catch {
    return false;
  } finally {
    image?.close();
    device?.destroy();
  }
}

export async function chooseDisplay(mode, size) {
  if (!navigator.gpu) return;
  const copy = mode === "copy";
  const probe = !copy && mode !== "direct" && navigator.platform.startsWith("Linux");
  const choices = ["high-performance", "low-power"];
  if (copy) choices.reverse();
  let fallback;
  for (const powerPreference of choices) {
    let adapter = await navigator.gpu.requestAdapter({ powerPreference });
    // Chromium may return null on the first request while Vulkan starts.
    if (!adapter && powerPreference === choices[0]) {
      adapter = await navigator.gpu.requestAdapter({ powerPreference });
    }
    if (!adapter) continue;
    if (!probe || await canPresent(adapter, size)) return { copy, powerPreference };
    // Prefer the integrated GPU when pixels must be read back to system RAM.
    fallback = { copy: true, powerPreference };
  }
  return fallback;
}

// Some Linux drivers lose the entire WebGPU device when Chromium imports
// the canvas texture into ANGLE. Read the finished surface into two reusable
// buffers instead. An uncapped game can render while the page is still
// displaying both buffers. In that case wait for a later repaint to copy.
function copiedFrames(device, display) {
  const slots = [{}, {}];
  let submitted = 0, sent = 0;
  return surface => {
    const slot = slots.pop();
    if (slot) return read(surface, slot).finally(() => slots.push(slot));
  };
  async function read(surface, slot) {
    const { width, height } = surface;
    const stride = Math.ceil(width / 64) * 64; // WebGPU rows are aligned to 256 bytes.
    const size = stride * height * 4;
    if (slot.pixels?.byteLength !== size) {
      slot.buffer?.destroy();
      slot.buffer = device.createBuffer({
        size, usage: GPUBufferUsage.MAP_READ | GPUBufferUsage.COPY_DST,
      });
      slot.pixels = new Uint8ClampedArray(size);
    }
    const commands = device.createCommandEncoder();
    commands.copyTextureToBuffer(
      { texture: surface }, { buffer: slot.buffer, bytesPerRow: stride * 4 }, [width, height],
    );
    device.queue.submit([commands.finish()]);
    const frame = ++submitted;
    await slot.buffer.mapAsync(GPUMapMode.READ);
    // The two buffers can map out of order, even across a canvas resize.
    if (frame < sent) return slot.buffer.unmap();
    sent = frame;
    slot.pixels.set(new Uint8Array(slot.buffer.getMappedRange()));
    slot.buffer.unmap();
    slot.pixels = await display(slot.pixels, width, stride);
  }
}

export async function createGpu({ canvas, memory, release, display, powerPreference = "high-performance" }) {
  if (!canvas) {
    return {
      horizon_gpu: new Proxy({}, {
        get(_, name) {
          if (name === "release" && release) return release;
          return () => { throw new Error(`WebGPU ${String(name)} called outside the rendering worker`); };
        },
      }),
    };
  }

  const adapter = await navigator.gpu?.requestAdapter({ powerPreference });
  if (!adapter) throw new Error("No WebGPU adapter is available for Horizon");
  const context = display ? null : canvas.getContext("webgpu");
  if (!display && !context) throw new Error("No WebGPU canvas context is available for Horizon");

  const format = display ? "rgba8unorm" : navigator.gpu.getPreferredCanvasFormat();
  const features = [
    "indirect-first-instance", "float32-filterable", "rg11b10ufloat-renderable",
    "depth32float-stencil8", "bgra8unorm-storage",
  ].filter(f => adapter.features.has(f));

  // IDL limits use inherited getters. Request the hardware's actual limits for
  // texture arrays and storage buffers and report the granted values to Rust.
  function limitsOf(gpu) {
    const limits = {};
    for (const key in gpu.limits) {
      if (typeof gpu.limits[key] === "number") limits[key] = gpu.limits[key];
    }
    return limits;
  }
  const device = await adapter.requestDevice({ requiredFeatures: features, requiredLimits: limitsOf(adapter) });
  console.info("Horizon WebGPU", adapter.info?.vendor, display ? "copy" : "direct");
  const info = JSON.stringify({
    name: adapter.info?.description || adapter.info?.vendor || "WebGPU",
    fallback: !!adapter.info?.isFallbackAdapter,
    limits: limitsOf(device), features, format,
  });

  const events = [];
  let failure;
  function fail(error) {
    failure ??= error;
  }
  function errorMessage(error) {
    if (!error) return "";
    const kind = error instanceof GPUOutOfMemoryError ? "out-of-memory"
      : error instanceof GPUInternalError ? "internal" : "validation";
    return `${kind}:${error.message}`;
  }
  function uncaptured(error) {
    const message = errorMessage(error);
    console.error("WebGPU", message);
    events.push(message);
  }
  device.addEventListener("uncapturederror", event => {
    event.preventDefault();
    uncaptured(event.error);
  });
  device.lost.then(reason => {
    events.push(`lost:${reason.message}`);
    // A pending readback can reject before loss is delivered. Prefer the
    // device diagnosis to the resulting map or queue cancellation.
    failure = new Error(`WebGPU device lost: ${reason.message}`);
  });

  let next = 1;
  let submission = 0, finished = 0;
  // Empty submissions mark texture upload bands. Remember their completion
  // points so a wait for band N can overlap the transfer of band N+1.
  // Ordinary draws use the presentation fence and pay no extra round trip.
  const uploads = new Map();
  function markUpload(index) {
    const done = device.queue.onSubmittedWorkDone();
    uploads.set(index, done);
    done.then(() => {
      finished = Math.max(finished, index);
      uploads.delete(index);
    }, () => uploads.delete(index));
  }
  const objects = new Map([[0, device]]);
  function keep(value) {
    if (value === undefined) return 0;
    const id = next++;
    objects.set(id, value);
    return id;
  }
  function get(id) {
    const value = objects.get(id >>> 0);
    if (value === undefined) throw new Error(`WebGPU handle ${id} is no longer live`);
    return value instanceof LazyPipeline ? value.pipeline() : value;
  }

  // Render pipelines made outside an error scope compile through
  // createRenderPipelineAsync: Chromium compiles those on GPU-process worker
  // threads in parallel, while createRenderPipeline compiles one after another
  // on the GPU process's main thread, in front of every later command. The
  // game makes some 230 pipelines at start; the world's terrain variants take
  // 0.3 to 0.6 s each, and the loading screen's first frame used to wait for
  // all of them. A pipeline used before its compile finishes is made
  // synchronously right then, so nothing waits on a promise. An async failure
  // falls back to the synchronous call too. That call runs in its own error
  // scopes, whose errors go to the same event list as uncaptured ones: an
  // error belongs to where the pipeline was asked for (outside any scope), not
  // to a scope the game may have open when the fallback runs. Inside an error
  // scope (shader packs check their pipelines that way) creation stays
  // synchronous.
  let errorScopes = 0;
  const ASYNC_PIPELINES = typeof device.createRenderPipelineAsync === "function";
  class LazyPipeline {
    constructor(desc) {
      this.desc = desc;
      this.ready = undefined;
      device.createRenderPipelineAsync(desc).then(
        made => {
          this.ready ??= made;
          this.desc = undefined;
        },
        () => { this.pipeline(); },
      ).catch(fail);
    }
    pipeline() {
      if (!this.ready) {
        device.pushErrorScope("out-of-memory");
        device.pushErrorScope("internal");
        device.pushErrorScope("validation");
        try {
          this.ready = device.createRenderPipeline(this.desc);
        } finally {
          this.desc = undefined;
          for (const scope of [device.popErrorScope(), device.popErrorScope(), device.popErrorScope()]) {
            scope.then(error => error && uncaptured(error), fail);
          }
        }
      }
      return this.ready;
    }
  }

  // WebGPU forbids overlapping getMappedRange calls, even for two reads.
  // Share a single mapping until unmap, including nonzero mapAsync offsets.
  const mappings = new WeakMap();
  function mapView(buffer, offset, size) {
    const view = { offset, data: buffer.getMappedRange(offset, size) };
    mappings.set(buffer, view);
    return view;
  }
  function mappedBytes(range, size) {
    const { buffer, offset } = get(range);
    // Mapped-at-creation buffers have no mapAsync callback.
    try {
      const view = mappings.get(buffer) ?? mapView(buffer, 0, buffer.size);
      return new Uint8Array(view.data, offset - view.offset, size >>> 0);
    } catch (error) {
      // Device loss can detach a buffer before the lost promise settles.
      fail(error);
    }
  }

  const decoder = new TextDecoder();
  const encoder = new TextEncoder();
  // Re-read memory.buffer on every call because the shared heap can grow.
  const bytes = (ptr, size) => new Uint8Array(memory.buffer, ptr >>> 0, size >>> 0);
  const words = (ptr, count) => new Uint32Array(memory.buffer, ptr >>> 0, count >>> 0);
  function output(ptr, capacity, text) {
    const data = encoder.encode(text).subarray(0, capacity);
    bytes(ptr, data.length).set(data);
    return data.length;
  }
  // Walk only containers. A JSON.parse reviver crosses into JS for every
  // scalar, including each coordinate of every animated texture upload.
  function resolveHandles(value) {
    if (typeof value.$ === "number") return get(value.$);
    for (const key in value) {
      const child = value[key];
      if (child === null) {
        // None omits a dictionary member but keeps an empty array slot.
        if (!Array.isArray(value)) delete value[key];
      } else if (typeof child === "object") {
        value[key] = resolveHandles(child);
      }
    }
    return value;
  }
  const message = (ptr, size) => resolveHandles(JSON.parse(decoder.decode(bytes(ptr, size).slice())));

  // Browser promises signal the worker asynchronously. The rendering loop
  // drains completed callback IDs on submission and device polling.
  let nextCallback = 1;
  const pending = new Set();
  const ready = [];
  function track(promise) {
    const id = nextCallback++;
    const finish = result => {
      pending.delete(action);
      ready.push(result);
    };
    const action = promise.then(() => finish(id), () => finish(-id));
    pending.add(action);
    return id;
  }

  // JSPI can yield the worker in the middle of a frame, expiring WebGPU's
  // canvas texture. Keep a stable render target and acquire only at present.
  let descriptor, surface, latest, repaint, requestedAt;
  function resetRepaint() {
    if (repaint !== undefined) cancelAnimationFrame(repaint);
    repaint = undefined;
    latest?.destroy();
    latest = undefined;
  }
  function configure({ width, height, format, viewFormats, usage }) {
    resetRepaint();
    surface?.destroy();
    canvas.width = width;
    canvas.height = height;
    context?.configure({ device, format, usage: GPUTextureUsage.COPY_DST | GPUTextureUsage.RENDER_ATTACHMENT });
    descriptor = {
      label: "Horizon surface", size: [width, height], format, viewFormats,
      usage: usage | GPUTextureUsage.COPY_SRC,
    };
    surface = device.createTexture(descriptor);
  }
  const copy = display && copiedFrames(device, display);
  function paint(texture) {
    if (copy) return copy(texture);
    try {
      const commands = device.createCommandEncoder();
      commands.copyTextureToTexture(
        { texture }, { texture: context.getCurrentTexture() }, [texture.width, texture.height],
      );
      device.queue.submit([commands.finish()]);
    } catch (error) {
      // Canvas acquisition can fail synchronously, before the queue fence.
      fail(error);
    }
  }
  function paintLatest() {
    repaint = undefined;
    paint(latest)?.catch(fail);
  }
  function present(vsync = true) {
    if (vsync) {
      if (latest) resetRepaint();
      return paint(surface) ?? device.queue.onSubmittedWorkDone();
    }
    // Chromium has a limited pool of canvas buffers. Present at most once
    // per repaint, keeping the last complete frame available even when JSPI
    // suspends Rust partway through drawing the next one.
    const next = latest ?? device.createTexture(descriptor);
    latest = surface;
    surface = next;
    if (repaint === undefined) {
      requestedAt = performance.now();
      repaint = requestAnimationFrame(paintLatest);
    }
    return device.queue.onSubmittedWorkDone();
  }

  // Some Chromium workers keep running the short uncapped tasks while both
  // animation callbacks and incoming window events wait. Bound that backlog.
  const repaintOverdue = () => repaint !== undefined && performance.now() - requestedAt > 32;
  return { repaintOverdue, get failure() { return failure; }, horizon_gpu: {
    info: (ptr, size) => output(ptr, size, info),
    pending: () => events.length !== 0,
    event: (ptr, size) => output(ptr, size, events.shift()),
    read_error: new WebAssembly.Suspending(async (scope, ptr, size) => {
      const error = await get(scope);
      return error ? output(ptr, size, errorMessage(error)) : 0;
    }),
    compilation_info: new WebAssembly.Suspending(async (shader, ptr, size) => {
      const { messages } = await get(shader).getCompilationInfo();
      const list = messages.map(m => [m.type, `${m.lineNum}:${m.linePos} ${m.message}`]);
      // Preserve valid JSON even when a shader produces thousands of diagnostics.
      while (encoder.encode(JSON.stringify(list)).length > size) list.length >>= 1;
      return output(ptr, size, JSON.stringify(list));
    }),
    wait_for_queue: new WebAssembly.Suspending(submission => {
      const index = submission >>> 0;
      const work = index && index <= finished ? null : uploads.get(index) ?? device.queue.onSubmittedWorkDone();
      return Promise.all([...pending, work?.catch(fail)]);
    }),
    work_done: () => track(device.queue.onSubmittedWorkDone()),
    completed: () => ready.shift() || 0,
    invoke(target, ptr, size) {
      const [method, ...args] = message(ptr, size);
      if (method === "configure") {
        configure(...args);
        return 0;
      }
      if (method === "getCurrentTexture") return keep(surface);
      if (method === "pushErrorScope") errorScopes++;
      if (method === "popErrorScope") errorScopes = Math.max(0, errorScopes - 1);
      // An "auto" layout pipeline is asked for its bind group layouts right
      // away, which would force the synchronous compile anyway.
      if (method === "createRenderPipeline" && !target && !errorScopes && ASYNC_PIPELINES && args[0]?.layout !== "auto") {
        return keep(new LazyPipeline(...args));
      }
      const object = get(target);
      if (method === "unmap" || method === "destroy") mappings.delete(object);
      return keep(object[method](...args));
    },
    release: id => { objects.delete(id >>> 0); },
    write_buffer: (buffer, offset, ptr, size) => device.queue.writeBuffer(get(buffer), offset, bytes(ptr, size)),
    write_texture(ptr, size, data, len) {
      const [texture, layout, extent] = message(ptr, size);
      device.queue.writeTexture(texture, bytes(data, len), layout, extent);
    },
    map_buffer(id, mode, offset, size) {
      const buffer = get(id);
      return track(buffer.mapAsync(mode, offset, size >>> 0).then(() => {
        mapView(buffer, offset, size >>> 0);
      }));
    },
    // wgpu validates a requested range after creating its handle. Access
    // the bytes only once that validation has succeeded.
    get_range: (id, offset) => keep({ buffer: get(id), offset }),
    read_range(range, ptr, size) {
      const data = mappedBytes(range, size);
      if (data) bytes(ptr, size).set(data);
    },
    write_range: (range, ptr, size) => mappedBytes(range, size)?.set(bytes(ptr, size)),
    submit(ptr, count) {
      device.queue.submit(Array.from(words(ptr, count), get));
      const index = ++submission;
      if (!count) markUpload(index);
      return index;
    },
    present: vsync => present(vsync).catch(fail),
    bind_group(pass, index, group, ptr, count) {
      const binding = group ? get(group) : null;
      if (count) get(pass).setBindGroup(index, binding, words(ptr, count), 0, count);
      else get(pass).setBindGroup(index, binding);
    },
    pipeline: (pass, id) => get(pass).setPipeline(get(id)),
    vertex: (pass, slot, buffer, offset, size) => get(pass).setVertexBuffer(slot, buffer ? get(buffer) : null, offset, size || undefined),
    index: (pass, buffer, wide, offset, size) =>
      get(pass).setIndexBuffer(get(buffer), wide ? "uint32" : "uint16", offset, size || undefined),
    draw: (pass, count, instances, first, start) => get(pass).draw(count, instances, first, start),
    draw_indexed: (pass, count, instances, first, base, start) =>
      get(pass).drawIndexed(count, instances, first, base, start),
    indirect(pass, buffer, offset, count, indexed) {
      const commands = get(pass);
      const data = get(buffer);
      for (let i = 0; i < count; i++) {
        if (indexed) commands.drawIndexedIndirect(data, offset + 20 * i);
        else commands.drawIndirect(data, offset + 16 * i);
      }
    },
    scissor: (pass, x, y, width, height) => get(pass).setScissorRect(x, y, width, height),
    viewport: (pass, x, y, width, height, near, far) => get(pass).setViewport(x, y, width, height, near, far),
    end: pass => get(pass).end(),
    copy_pixels(encoder, src, offset, stride, rows, dest, mipLevel, x, y, z, width, height, layers) {
      get(encoder).copyBufferToTexture(
        { buffer: get(src), offset, bytesPerRow: stride < 0 ? undefined : stride, rowsPerImage: rows < 0 ? undefined : rows },
        { texture: get(dest), mipLevel, origin: [x, y, z] }, [width, height, layers],
      );
    },
    copy(encoder, src, start, dest, offset, size) {
      const source = get(src);
      get(encoder).copyBufferToBuffer(source, start, get(dest), offset, size < 0 ? source.size - start : size);
    },
  } };
}

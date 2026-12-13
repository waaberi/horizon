// Browser half of the wgpu custom backend. The game worker owns the device,
// canvas and GPU handles. Releasing a final Arc on a helper worker is allowed
// when its host forwards the ID back to the game worker.
export async function requestAdapter(copyFrame = false) {
  // Prefer the integrated GPU when pixels will be read back to system RAM.
  const choices = ["high-performance", "low-power"];
  if (copyFrame) choices.reverse();
  for (const powerPreference of choices) {
    const adapter = await navigator.gpu?.requestAdapter({ powerPreference });
    if (adapter) return adapter;
  }
  return null;
}

// Some Linux drivers lose the entire WebGPU device when Chromium imports
// the canvas texture into ANGLE. Read the finished surface into two reusable
// buffers instead. The game worker waits for the older frame before reuse.
function copiedFrames(device, display) {
  const slots = [{}, {}];
  let next = 0;
  return async surface => {
    const { width, height } = surface;
    const stride = Math.ceil(width / 64) * 64; // WebGPU rows are aligned to 256 bytes.
    const slot = slots[next];
    next ^= 1;
    if (slot.image?.width !== stride || slot.image.height !== height) {
      slot.buffer?.destroy();
      slot.buffer = device.createBuffer({
        size: stride * height * 4, usage: GPUBufferUsage.MAP_READ | GPUBufferUsage.COPY_DST,
      });
      slot.image = new ImageData(stride, height);
    }
    const commands = device.createCommandEncoder();
    commands.copyTextureToBuffer(
      { texture: surface }, { buffer: slot.buffer, bytesPerRow: stride * 4 }, [width, height],
    );
    device.queue.submit([commands.finish()]);
    await slot.buffer.mapAsync(GPUMapMode.READ);
    slot.image.data.set(new Uint8Array(slot.buffer.getMappedRange()));
    slot.buffer.unmap();
    slot.image = await display(slot.image, width);
  };
}

export async function createGpu({ canvas, memory, release, display }) {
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

  const adapter = await requestAdapter(!!display);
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
  const info = JSON.stringify({
    name: adapter.info?.description || adapter.info?.vendor || "WebGPU",
    fallback: !!adapter.info?.isFallbackAdapter,
    limits: limitsOf(device), features, format,
  });

  const events = [];
  function errorMessage(error) {
    if (!error) return "";
    const kind = error instanceof GPUOutOfMemoryError ? "out-of-memory"
      : error instanceof GPUInternalError ? "internal" : "validation";
    return `${kind}:${error.message}`;
  }
  device.addEventListener("uncapturederror", event => {
    event.preventDefault();
    const message = errorMessage(event.error);
    console.error("WebGPU", message);
    events.push(message);
  });
  device.lost.then(reason => {
    console.error("WebGPU device lost", reason.message);
    events.push(`lost:${reason.message}`);
  });

  let next = 1;
  let submission = 0;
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
    return value;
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
  function revive(_, value) {
    // None represents an omitted dictionary member, or a null array slot.
    if (value === null && !Array.isArray(this)) return undefined;
    if (typeof value?.$ === "number") return get(value.$);
    return value;
  }
  const message = (ptr, size) => JSON.parse(decoder.decode(bytes(ptr, size).slice()), revive);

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
  let surface;
  function configure({ width, height, format, viewFormats, usage }) {
    surface?.destroy();
    canvas.width = width;
    canvas.height = height;
    context?.configure({ device, format, usage: GPUTextureUsage.COPY_DST | GPUTextureUsage.RENDER_ATTACHMENT });
    surface = device.createTexture({
      label: "Horizon surface", size: [width, height], format, viewFormats,
      usage: usage | GPUTextureUsage.COPY_SRC,
    });
  }
  const copy = display && copiedFrames(device, display);
  function present() {
    if (copy) return copy(surface);
    const commands = device.createCommandEncoder();
    commands.copyTextureToTexture(
      { texture: surface }, { texture: context.getCurrentTexture() }, [surface.width, surface.height],
    );
    device.queue.submit([commands.finish()]);
    return device.queue.onSubmittedWorkDone();
  }

  return { horizon_gpu: {
    info: (ptr, size) => output(ptr, size, info),
    pending: () => events.length !== 0,
    event: (ptr, size) => output(ptr, size, events.shift()),
    pop_error: new WebAssembly.Suspending(async (ptr, size) =>
      output(ptr, size, errorMessage(await device.popErrorScope()))),
    compilation_info: new WebAssembly.Suspending(async (shader, ptr, size) => {
      const { messages } = await get(shader).getCompilationInfo();
      const list = messages.map(m => [m.type, `${m.lineNum}:${m.linePos} ${m.message}`]);
      // Preserve valid JSON even when a shader produces thousands of diagnostics.
      while (encoder.encode(JSON.stringify(list)).length > size) list.length >>= 1;
      return output(ptr, size, JSON.stringify(list));
    }),
    wait_for_queue: new WebAssembly.Suspending(() => Promise.all([...pending, device.queue.onSubmittedWorkDone()])),
    work_done: () => track(device.queue.onSubmittedWorkDone()),
    completed: () => ready.shift() || 0,
    invoke(target, ptr, size) {
      const [method, ...args] = message(ptr, size);
      if (method === "configure") {
        configure(...args);
        return 0;
      }
      if (method === "getCurrentTexture") return keep(surface);
      return keep(get(target)[method](...args));
    },
    release: id => { objects.delete(id >>> 0); },
    write_buffer: (buffer, offset, ptr, size) => device.queue.writeBuffer(get(buffer), offset, bytes(ptr, size)),
    write_texture(ptr, size, data, len) {
      const [texture, layout, extent] = message(ptr, size);
      device.queue.writeTexture(texture, bytes(data, len), layout, extent);
    },
    map_buffer: (buffer, mode, offset, size) => track(get(buffer).mapAsync(mode, offset, size >>> 0)),
    get_range: (buffer, offset, size) => keep(new Uint8Array(get(buffer).getMappedRange(offset, size >>> 0))),
    read_range: (range, ptr, size) => bytes(ptr, size).set(get(range)),
    write_range: (range, ptr, size) => get(range).set(bytes(ptr, size)),
    submit(ptr, count) {
      device.queue.submit(Array.from(words(ptr, count), get));
      return ++submission;
    },
    present,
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
    copy(encoder, src, start, dest, offset, size) {
      const source = get(src);
      get(encoder).copyBufferToBuffer(source, start, get(dest), offset, size < 0 ? source.size - start : size);
    },
  } };
}

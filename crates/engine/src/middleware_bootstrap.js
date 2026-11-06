// Runs before the user module and before Deno.core is hidden. The factory is
// called with trusted, bounded JSON and deleted before the module is loaded.
(() => {
  "use strict";
  const step = globalThis.Deno.core.ops.op_middleware_step;
  const create = Object.create;
  const freeze = Object.freeze;
  const define = Object.defineProperty;
  const keys = Object.keys;
  const setPrototypeOf = Object.setPrototypeOf;
  const stringify = JSON.stringify;
  const parse = JSON.parse;
  const isArray = Array.isArray;
  const isSafeInteger = Number.isSafeInteger;
  const apply = Reflect.apply;
  const mapGet = Map.prototype.get;
  const mapSet = Map.prototype.set;
  const weakGet = WeakMap.prototype.get;
  const weakSet = WeakMap.prototype.set;
  const NativeMap = Map;
  const NativeWeakMap = WeakMap;
  const NativeError = Error;
  const NativeTypeError = TypeError;

  // Ambient clocks and RNG cannot be replayed. Host timers are journaled.
  define(globalThis, "Date", { value: undefined, writable: false, configurable: false });
  define(Math, "random", {
    value: () => { throw new NativeError("randomness is unavailable in middleware"); },
    writable: false,
    configurable: false,
  });
  for (const name of ["Intl", "performance", "Temporal", "crypto", "WeakRef", "FinalizationRegistry"]) {
    define(globalThis, name, { value: undefined, writable: false, configurable: false });
  }

  function mapRead(map, key) { return apply(mapGet, map, [key]); }
  function mapWrite(map, key, value) { apply(mapSet, map, [key, value]); }
  function weakRead(map, key) { return apply(weakGet, map, [key]); }
  function weakWrite(map, key, value) { apply(weakSet, map, [key, value]); }
  function field(object, name, value) {
    define(object, name, { value, enumerable: true, writable: true, configurable: true });
  }
  function request(op) {
    const result = create(null);
    field(result, "op", op);
    return result;
  }
  function doStep(payload) {
    const reply = step(stringify(payload));
    if (reply.kind === "suspended") throw new NativeError("middleware suspended");
    if (reply.kind === "rejected") throw new NativeError("middleware effect rejected");
    if (reply.kind === "failure") {
      const error = new NativeError("middleware effect failed");
      define(error, "code", { value: reply.code, enumerable: true });
      throw error;
    }
    return reply.value;
  }

  function factory(input) {
    const variants = new NativeMap();
    const variantHandles = new NativeWeakMap();
    const serviceRefs = new NativeWeakMap();
    const serviceHandles = new NativeMap();
    const allowedServices = new NativeMap();
    for (let i = 0; i < input.serviceReads.length; i++) mapWrite(allowedServices, input.serviceReads[i], true);

    function cloneConfig(value) {
      if (isArray(value)) {
        const out = [];
        for (let i = 0; i < value.length; i++) field(out, `${i}`, cloneConfig(value[i]));
        return freeze(out);
      }
      if (value === null || typeof value !== "object") return value;
      const names = keys(value);
      if (names.includes("$number")) {
        const bits = value.$number;
        if (names.length !== 1 || typeof bits !== "string" || !/^[0-9a-f]{16}$/.test(bits)) throw new NativeTypeError("invalid middleware number");
        const buffer = new DataView(new ArrayBuffer(8));
        buffer.setUint32(0, Number.parseInt(bits.slice(0, 8), 16));
        buffer.setUint32(4, Number.parseInt(bits.slice(8), 16));
        const number = buffer.getFloat64(0);
        if (!Number.isFinite(number) || (isSafeInteger(number) && !Object.is(number, -0))) throw new NativeTypeError("invalid middleware number");
        return number;
      }
      const out = create(null);
      for (let i = 0; i < names.length; i++) field(out, names[i], cloneConfig(value[names[i]]));
      if (names.length === 1 && names[0] === "$resource" && typeof value.$resource === "string" && mapRead(allowedServices, value.$resource)) {
        weakWrite(serviceRefs, out, value.$resource);
      }
      return freeze(out);
    }

    for (let i = 0; i < input.variants.length; i++) {
      const spec = input.variants[i];
      const handle = freeze({
        id: spec.id,
        name: spec.name,
        revision: spec.revision,
        apply: async (overrides) => {
          let replicas = null;
          if (overrides !== undefined) {
            if (overrides === null || typeof overrides !== "object" || isArray(overrides)) throw new NativeTypeError("invalid apply overrides");
            const names = keys(overrides);
            if (names.length > 1 || (names.length === 1 && names[0] !== "replicas")) throw new NativeTypeError("invalid apply overrides");
            if (names.length === 1) {
              replicas = overrides.replicas;
              if (!isSafeInteger(replicas) || replicas < 0) throw new NativeTypeError("invalid replicas");
            }
          }
          const req = request("apply");
          field(req, "variantId", spec.id);
          field(req, "replicas", replicas);
          doStep(req);
        },
        ready: async () => {
          const req = request("ready");
          field(req, "variantId", spec.id);
          doStep(req);
        },
      });
      mapWrite(variants, spec.key, handle);
      weakWrite(variantHandles, handle, spec.id);
    }

    function service(id) {
      let handle = mapRead(serviceHandles, id);
      if (handle) return handle;
      handle = freeze({
        target: async (candidates) => {
          if (!isArray(candidates) || candidates.length === 0 || candidates.length > 64) throw new NativeTypeError("invalid candidates");
          const ids = [];
          const handles = [];
          setPrototypeOf(ids, null);
          setPrototypeOf(handles, null);
          for (let i = 0; i < candidates.length; i++) {
            const item = candidates[i];
            const variantId = item !== null && typeof item === "object" ? weakRead(variantHandles, item) : undefined;
            if (variantId === undefined) throw new NativeTypeError("foreign variant");
            field(ids, `${i}`, variantId);
            field(handles, `${i}`, item);
          }
          const req = request("serviceTarget");
          field(req, "serviceId", id);
          field(req, "candidates", ids);
          const selected = doStep(req);
          if (selected === null) return undefined;
          for (let i = 0; i < ids.length; i++) if (ids[i] === selected) return handles[i];
          throw new NativeError("invalid recorded target");
        },
        routeTo: async (target) => {
          const variantId = target !== null && typeof target === "object" ? weakRead(variantHandles, target) : undefined;
          if (variantId === undefined) throw new NativeTypeError("foreign variant");
          const req = request("serviceRoute");
          field(req, "serviceId", id);
          field(req, "variantId", variantId);
          doStep(req);
        },
      });
      mapWrite(serviceHandles, id, handle);
      return handle;
    }

    return freeze({
      target: freeze({
        replicas: input.targetReplicas,
        variants: (...requested) => {
          if (requested.length === 0 || requested.length > 64) throw new NativeTypeError("invalid variants");
          const result = [];
          for (let i = 0; i < requested.length; i++) {
            const handle = mapRead(variants, requested[i]);
            if (!handle) throw new NativeTypeError("unknown variant");
            field(result, `${i}`, handle);
          }
          return freeze(result);
        },
      }),
      config: cloneConfig(input.config),
      resource: (reference) => {
        const id = reference !== null && typeof reference === "object" ? weakRead(serviceRefs, reference) : undefined;
        if (id === undefined) throw new NativeTypeError("foreign resource reference");
        return service(id);
      },
      sleep: async (millis) => {
        if (!isSafeInteger(millis) || millis < 0) throw new NativeTypeError("invalid duration");
        const req = request("sleep");
        field(req, "millis", millis);
        doStep(req);
      },
      fetch: async (url) => {
        if (typeof url !== "string") throw new NativeTypeError("invalid URL");
        const req = request("fetch");
        field(req, "url", url);
        const response = doStep(req);
        const status = response.status;
        const body = response.body;
        return freeze({ ok: status >= 200 && status < 300, status, text: async () => body, json: async () => parse(body) });
      },
    });
  }

  define(globalThis, "__apsides_middleware_factory", { value: factory, configurable: true });
})();

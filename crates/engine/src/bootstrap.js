"use strict";
// Host callbacks are arguments to this closure. No host namespace, module
// loader or callback registry is ever installed on the handler's global.
((opFetch, opOutputWrite, opLog) => {
  // Capture primordials before any user code can replace them. In particular
  // a user-supplied Reflect.construct must never see the native constructor.
  const construct = Reflect.construct;
  const apply = Reflect.apply;
  const NativeTypeError = TypeError;
  const NativeJSONStringify = JSON.stringify;
  const NativeUint8Array = Uint8Array;
  const nativeObjectEntries = Object.entries;
  const nativeObjectToString = Object.prototype.toString;
  const nativeCodePointAt = String.prototype.codePointAt;

  // Avoids `value instanceof NativeUint8Array`, which consults
  // `NativeUint8Array[Symbol.hasInstance]` -- itself an ordinary,
  // reassignable property -- at every call, not just once at bootstrap.
  // `Object.prototype.toString`'s `[object <Tag>]` behavior does not
  // consult `Symbol.hasInstance`, but per spec it *does* consult the
  // argument's own `Symbol.toStringTag` before falling back to its
  // built-in tag, so `Uint8Array.prototype[Symbol.toStringTag]` being
  // reassigned can still make this misclassify a real `Uint8Array` (or
  // classify a look-alike object as one). That is an accepted, bounded
  // gap, not a guard defeat: a misclassification only changes which
  // branch of `toBytes` runs (a `TypeError`, or treating a non-buffer as
  // one) -- it never exposes `opFetch`/`opOutputWrite`/`opLog`, and the
  // actual `#[buffer]` marshalling at the Rust/V8 boundary (`ops.rs`)
  // independently validates the real V8 object kind regardless of what
  // this check, or `Object.prototype.toString`, concluded -- a value that
  // is not truly a typed array can never reach the ops as bytes no matter
  // what this function returns.
  function isUint8Array(value) {
    return apply(nativeObjectToString, value, []) === "[object Uint8Array]";
  }

  // A minimal, self-contained UTF-8 encoder: a bare V8 context has no
  // TextEncoder, and
  // this must stay usable from a closure that persists past bootstrap, so
  // it touches nothing but its own arguments/locals and the captured
  // values above. Two passes (`utf8ByteLength` then this) so the result
  // can be written directly into a preallocated `Uint8Array` via integer-
  // indexed `[[Set]]` -- unlike a plain `Array`'s indexed assignment, a
  // typed array's integer-indexed exotic `[[Set]]` for an in-range index
  // writes straight to the backing buffer and never consults the
  // prototype chain, so it cannot be intercepted by an
  // `Object.defineProperty(Array.prototype, "0", { set() {...} })`-style
  // hijack the way building a plain `Array` first (via index assignment,
  // then `Uint8Array.from`) could have been -- `Array.prototype.from`'s
  // iterable path also consults `Symbol.iterator`, another hijack surface
  // this sidesteps entirely by never producing an intermediate `Array`.
  function utf8ByteLength(text) {
    let length = 0;
    for (let i = 0; i < text.length; i++) {
      const code = apply(nativeCodePointAt, text, [i]);
      if (code > 0xffff) {
        i++;
      }
      if (code < 0x80) {
        length += 1;
      } else if (code < 0x800) {
        length += 2;
      } else if (code < 0x10000) {
        length += 3;
      } else {
        length += 4;
      }
    }
    return length;
  }

  function utf8Encode(text) {
    const result = new NativeUint8Array(utf8ByteLength(text));
    let offset = 0;
    for (let i = 0; i < text.length; i++) {
      let code = apply(nativeCodePointAt, text, [i]);
      if (code > 0xffff) {
        i++;
      }
      if (code < 0x80) {
        result[offset++] = code;
      } else if (code < 0x800) {
        result[offset++] = 0xc0 | (code >> 6);
        result[offset++] = 0x80 | (code & 0x3f);
      } else if (code < 0x10000) {
        result[offset++] = 0xe0 | (code >> 12);
        result[offset++] = 0x80 | ((code >> 6) & 0x3f);
        result[offset++] = 0x80 | (code & 0x3f);
      } else {
        result[offset++] = 0xf0 | (code >> 18);
        result[offset++] = 0x80 | ((code >> 12) & 0x3f);
        result[offset++] = 0x80 | ((code >> 6) & 0x3f);
        result[offset++] = 0x80 | (code & 0x3f);
      }
    }
    return result;
  }

  function toBytes(input) {
    if (input === undefined || input === null) {
      return new NativeUint8Array(0);
    }
    if (isUint8Array(input)) {
      return input;
    }
    if (typeof input === "string") {
      return utf8Encode(input);
    }
    throw new NativeTypeError("body must be a string or a Uint8Array");
  }

  function throwIfError(outcome) {
    if (outcome.outcome === "error") {
      const err = new NativeTypeError(outcome.message);
      err.code = outcome.code;
      throw err;
    }
  }

  function isValidLogLevel(level) {
    return (
      level === "debug" || level === "info" || level === "warn" || level === "error"
    );
  }

  const apsides = Object.freeze({
    fetch: async (url, options) => {
      const opts = options || {};
      const method = opts.method || "GET";
      const headers = opts.headers ? nativeObjectEntries(opts.headers) : [];
      const bodyBytes = toBytes(opts.body);
      const outcome = await opFetch(NativeJSONStringify({ url, method, headers }), bodyBytes);
      throwIfError(outcome);
      return {
        status: outcome.status,
        headers: outcome.headers,
        body: outcome.body,
      };
    },
    /**
     * Writes `key` of declared output `id`. `data` must be a `string` or a
     * `Uint8Array` of **valid UTF-8 text** -- the value lands in the output
     * ConfigMap's `data` field (never `binaryData`), and Kubernetes
     * ConfigMap `data` values are themselves required to be UTF-8, so a
     * `data` argument that is not valid UTF-8 throws synchronously here,
     * before anything is buffered or written. Buffered in memory for the
     * rest of this invocation and committed to Kubernetes only after the
     * handler returns successfully, as one server-side apply per declared
     * output (see IR-CONTRACT.md, "Handlers and outputs").
     *
     * Contract per output, across invocations: the keys written in *this*
     * invocation (if it writes to this output at all) replace all of this
     * handler's own keys in it. Keys another field manager owns -- another
     * handler's output, or a key set by `kubectl apply`/`kubectl edit` --
     * are never touched and always survive. An invocation that never calls
     * `writeOutput` for this output leaves this handler's own keys in it
     * unchanged; a handler can therefore never empty an output simply by
     * not writing to it this invocation.
     * @param {string} id a declared output id
     * @param {string} key `[-._a-zA-Z0-9]+`, at most 253 characters, never
     *   exactly `.` or `..`
     * @param {string | Uint8Array} data valid UTF-8 text
     * @throws {Error} with `.code` `UNDECLARED_OUTPUT_ID`, `INVALID_KEY`,
     *   `DATA_TOO_LARGE`, `OPS_CLOSED` (called after the handler returned),
     *   or `SINK_REJECTED` (the controller's sink refuses `data` that is not
     *   valid UTF-8)
     */
    writeOutput: (id, key, data) => {
      const outcome = opOutputWrite(id, key, toBytes(data));
      throwIfError(outcome);
    },
    log: (level, message) => {
      if (!isValidLogLevel(level)) {
        throw new NativeTypeError(
          `apsides.log level must be one of "debug", "info", "warn", "error"; got ${level}`,
        );
      }
      let text = message;
      if (typeof message !== "string") {
        // JSON.stringify returns undefined for `undefined`, functions and
        // symbols and throws for BigInts and cycles; none of that may
        // escape a log call. The fallback names only the value's type,
        // which `typeof` reports and handler code cannot redefine.
        try {
          text = NativeJSONStringify(message);
        } catch {
          text = undefined;
        }
        if (typeof text !== "string") {
          text = `[unserializable ${typeof message}]`;
        }
      }
      opLog(level, text);
    },
  });
  Object.defineProperty(globalThis, "apsides", {
    value: apsides,
    writable: false,
    configurable: false,
  });

  // The only log path enforces per-line and per-invocation limits.
  delete globalThis.console;

  // Layer 2: make growing any ArrayBuffer/SharedArrayBuffer impossible,
  // regardless of construction route.
  function guardResizable(name) {
    const Native = globalThis[name];
    if (typeof Native !== "function") {
      return;
    }
    function Guarded(length) {
      if (new.target === undefined) {
        throw new NativeTypeError(`Constructor ${name} requires 'new'`);
      }
      // Never forwards a second argument: the native constructor is only
      // ever invoked with `length`, so there is no `options` value --
      // plain or a hostile getter -- for it to ever read a
      // `maxByteLength` from. Uses the captured `construct`, not
      // `Reflect.construct` (see the top of this script).
      return construct(Native, [length], new.target);
    }
    Guarded.prototype = Native.prototype;
    Object.defineProperty(Guarded, "name", { value: name, configurable: true });
    Object.defineProperty(Guarded, "length", { value: 1, configurable: true });
    // Copies exactly the two statics user code needs, instead of making
    // Native reachable via Object.setPrototypeOf(Guarded, Native) (the
    // review-flagged bug: that put Native within reach via
    // Object.getPrototypeOf(ArrayBuffer), and calling it directly with
    // {maxByteLength} commits the buffer's *initial* length through V8's
    // page allocator before .resize()/.transfer() are ever involved).
    {
      // `isView` is an `ArrayBuffer`-only static (`SharedArrayBuffer` has
      // no such method), hence the guard.
      if (typeof Native.isView === "function") {
        const nativeIsView = Native.isView;
        Object.defineProperty(Guarded, "isView", {
          value: (arg) => nativeIsView(arg),
          writable: false,
          configurable: true,
        });
      }
      Object.defineProperty(Guarded, Symbol.species, {
        get() {
          return this;
        },
        configurable: true,
      });
    }
    Object.defineProperty(Native.prototype, "constructor", {
      value: Guarded,
      writable: false,
      configurable: false,
    });

    Object.defineProperty(Native.prototype, "resize", {
      value: function resize() {
        throw new NativeTypeError(`${name}.prototype.resize is disabled in this sandbox`);
      },
      writable: false,
      configurable: false,
    });
    if (typeof Native.prototype.transfer === "function") {
      const nativeTransfer = Native.prototype.transfer;
      // Captured here, not read as `this.resizable` inside `transfer`
      // below: a plain `this.resizable` property read is itself a runtime
      // lookup that walks `this`'s prototype chain, which -- while not
      // exploitable today, since no resizable buffer instance can exist
      // for it to be checked against once construction is closed -- is
      // exactly the shape of lookup the invariant above forbids inside a
      // function that runs after bootstrap. Reading the descriptor here
      // instead, while `Native.prototype` is still pristine, and invoking
      // the captured getter through the captured `apply` keeps `transfer`
      // itself free of any post-bootstrap lookup, full stop.
      const resizableGetter = Object.getOwnPropertyDescriptor(
        Native.prototype,
        "resizable",
      ).get;
      Object.defineProperty(Native.prototype, "transfer", {
        value: function transfer(...args) {
          if (apply(resizableGetter, this, [])) {
            throw new NativeTypeError(
              `${name}.prototype.transfer of a resizable buffer is disabled in this sandbox`,
            );
          }
          // Uses the captured `apply`, not `Reflect.apply` (see the top of
          // this script): `Reflect.apply` at call time would hand
          // `nativeTransfer` to whatever function user code had replaced
          // `Reflect.apply` with.
          return apply(nativeTransfer, this, args);
        },
        writable: false,
        configurable: false,
      });
    }

    Object.defineProperty(globalThis, name, {
      value: Guarded,
      writable: false,
      configurable: false,
    });
    Object.freeze(Guarded);
    Object.freeze(Native.prototype);
  }
  guardResizable("ArrayBuffer");
  guardResizable("SharedArrayBuffer");
});

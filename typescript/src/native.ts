/**
 * The native kernel, loaded by napi-rs's generated loader, with its errors
 * turned into typed Jackline errors.
 */

import * as binding from "../native/index.js";
import { fromNative } from "./errors.js";

export type NativeKernel = binding.Kernel;

/** Every method call on the kernel throws typed Jackline errors. */
function wrap(kernel: binding.Kernel): binding.Kernel {
  return new Proxy(kernel, {
    get(target, prop, receiver) {
      const value: unknown = Reflect.get(target, prop, receiver);
      if (typeof value !== "function") return value;
      return (...args: unknown[]) => {
        try {
          return (value as (...a: unknown[]) => unknown).apply(target, args);
        } catch (err) {
          throw fromNative(err);
        }
      };
    },
  });
}

export function openKernel(path: string): NativeKernel {
  try {
    return wrap(binding.Kernel.open(path));
  } catch (err) {
    throw fromNative(err);
  }
}

export function memoryKernel(): NativeKernel {
  return wrap(binding.Kernel.memory());
}

export function manifestDigest(manifest: unknown): string {
  try {
    return binding.manifestDigest(manifest);
  } catch (err) {
    throw fromNative(err);
  }
}

/** Validate a quarantined extraction result against its JSON schema. */
export function validateExtraction(schema: unknown, value: unknown): unknown {
  try {
    return binding.validateExtraction(schema, value);
  } catch (err) {
    throw fromNative(err);
  }
}

/** What a model is told when a call with this refusal code is refused. */
export function modelMessage(code: string): string {
  return binding.modelMessage(code);
}

/** The hex canonical CBOR encoding of a value, as the kernel hashes it. */
export function canonicalHex(value: unknown): string {
  try {
    return binding.canonicalHex(value);
  } catch (err) {
    throw fromNative(err);
  }
}

/** The kernel's version: the workspace version in the root Cargo.toml. */
export const kernelVersion: string = binding.VERSION;

/** The version of the built-in price table. */
export const PRICE_TABLE_VERSION: string = binding.PRICE_TABLE_VERSION;

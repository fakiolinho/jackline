import { execFileSync, spawnSync } from "node:child_process";
import * as dgram from "node:dgram";
import * as dns from "node:dns";
import * as http from "node:http";
import * as net from "node:net";
import { Worker } from "node:worker_threads";

import { describe, expect, test, vi } from "vitest";

import * as jl from "../src/index.js";

async function listener(): Promise<{ server: net.Server; port: number }> {
  const server = net.createServer((socket) => socket.end());
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  if (typeof address !== "object" || address === null) throw new Error("no listener address");
  return { server, port: address.port };
}

function connect(port: number): Promise<void> {
  return new Promise((resolve, reject) => {
    const socket = net.createConnection({ host: "127.0.0.1", port }, () => {
      socket.end();
      resolve();
    });
    socket.on("error", reject);
  });
}

describe("strict mode", () => {
  test("refuses direct host network calls and restores the socket method", () => {
    const original = Object.getOwnPropertyDescriptor(net.Socket.prototype, "connect");
    expect(() =>
      jl.strict(() => {
        const socket = new net.Socket();
        try {
          socket.connect({ host: "127.0.0.1", port: 1 });
        } finally {
          socket.destroy();
        }
      }),
    ).toThrow(jl.UnmediatedCall);
    expect(Object.getOwnPropertyDescriptor(net.Socket.prototype, "connect")).toEqual(original);
  });

  test("warn mode emits a warning and keeps the original call", () => {
    const warning = vi.spyOn(process, "emitWarning").mockImplementation(() => {});
    try {
      jl.strict(
        () => {
          const socket = new net.Socket();
          socket.on("error", () => {});
          socket.connect({ host: "127.0.0.1", port: 1 });
          socket.destroy();
        },
        { mode: "warn" },
      );
      expect(warning).toHaveBeenCalledOnce();
      expect(String(warning.mock.calls[0]?.[0])).toContain("unmediated network connection");
      expect(warning.mock.calls[0]?.[1]).toMatchObject({ code: "JACKLINE_UNMEDIATED_CALL" });
    } finally {
      warning.mockRestore();
    }
  });

  test("nested contexts are refcounted and restore the socket method", () => {
    const original = Object.getOwnPropertyDescriptor(net.Socket.prototype, "connect");
    const warning = vi.spyOn(process, "emitWarning").mockImplementation(() => {});
    try {
      jl.strict(
        () => {
          expect(() =>
            jl.strict(() => {
              const socket = new net.Socket();
              socket.connect({ host: "127.0.0.1", port: 1 });
            }),
          ).toThrow(jl.UnmediatedCall);
          const socket = new net.Socket();
          socket.on("error", () => {});
          socket.connect({ host: "127.0.0.1", port: 1 });
          socket.destroy();
        },
        { mode: "warn" },
      );
      expect(warning).toHaveBeenCalled();
    } finally {
      warning.mockRestore();
    }
    expect(Object.getOwnPropertyDescriptor(net.Socket.prototype, "connect")).toEqual(original);
    expect(() => jl.strict(() => undefined, { mode: "nope" as never })).toThrow(TypeError);
  });

  test("refuses direct host subprocesses", () => {
    expect(() => jl.strict(() => spawnSync(process.execPath, ["-e", "0"]))).toThrow(jl.UnmediatedCall);
    expect(() => jl.strict(() => execFileSync(process.execPath, ["-e", "0"]))).toThrow(jl.UnmediatedCall);
  });

  test("a tool can spawn a subprocess while strict mode is active", async () => {
    const probe = jl.tool({ name: "probe_spawn", effect: "read_only" }, async () => {
      return execFileSync(process.execPath, ["-e", "process.stdout.write('ok')"], { encoding: "utf8" });
    });
    const result = await jl.strict(() =>
      jl.start(
        async (run) => {
          const handle = await run.call(probe);
          return run.reveal(handle);
        },
        [],
        { journal: jl.journal.memory() },
      ),
    );
    expect(result.status, String(result.error)).toBe("completed");
    expect(result.value).toBe("ok");
  });

  test("refuses direct host http, net.connect and fetch calls", async () => {
    const server = http.createServer((_req, res) => res.end("ok"));
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    const address = server.address();
    if (typeof address !== "object" || address === null) throw new Error("no HTTP address");
    try {
      expect(() =>
        jl.strict(() => {
          const socket = net.connect(address.port, "127.0.0.1");
          socket.on("error", () => {});
        }),
      ).toThrow(jl.UnmediatedCall);
      await expect(
        jl.strict(
          () =>
            new Promise<void>((resolve, reject) => {
              const req = http.get(`http://127.0.0.1:${address.port}/`, (res) => {
                res.resume();
                res.on("end", resolve);
              });
              req.on("error", reject);
            }),
        ),
      ).rejects.toThrow(jl.UnmediatedCall);
      expect(() => jl.strict(() => fetch(`http://127.0.0.1:${address.port}/`))).toThrow(jl.UnmediatedCall);
    } finally {
      server.close();
    }
  });

  test("a tool can fetch while strict mode is active", async () => {
    const server = http.createServer((_req, res) => res.end("ok"));
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    const address = server.address();
    if (typeof address !== "object" || address === null) throw new Error("no HTTP address");
    try {
      const probe = jl.tool({ name: "probe_http", effect: "read_only" }, async () => {
        const response = await fetch(`http://127.0.0.1:${address.port}/`);
        return await response.text();
      });
      const result = await jl.strict(() =>
        jl.start(
          async (run) => {
            const handle = await run.call(probe);
            return run.reveal(handle);
          },
          [],
          { journal: jl.journal.memory() },
        ),
      );
      expect(result.status, String(result.error)).toBe("completed");
      expect(result.value).toBe("ok");
    } finally {
      server.close();
    }
  });

  test("refuses direct host UDP sends", () => {
    expect(() =>
      jl.strict(() => {
        const socket = dgram.createSocket("udp4");
        try {
          socket.send(Buffer.from("x"), 9, "127.0.0.1");
        } finally {
          socket.close();
        }
      }),
    ).toThrow(jl.UnmediatedCall);
  });

  test("a tool can send UDP while strict mode is active", async () => {
    const receiver = dgram.createSocket("udp4");
    const received = new Promise<string>((resolve) => {
      receiver.once("message", (message) => resolve(message.toString()));
    });
    await new Promise<void>((resolve) => receiver.bind(0, "127.0.0.1", resolve));
    const address = receiver.address();
    if (typeof address !== "object" || address === null) throw new Error("no UDP address");
    try {
      const probe = jl.tool({ name: "probe_udp", effect: "read_only" }, async () => {
        const sender = dgram.createSocket("udp4");
        try {
          await new Promise<void>((resolve, reject) => {
            sender.send(Buffer.from("ping"), address.port, "127.0.0.1", (err) => {
              if (err) reject(err);
              else resolve();
            });
          });
        } finally {
          sender.close();
        }
        return await received;
      });
      const result = await jl.strict(() =>
        jl.start(
          async (run) => {
            const handle = await run.call(probe);
            return run.reveal(handle);
          },
          [],
          { journal: jl.journal.memory() },
        ),
      );
      expect(result.status, String(result.error)).toBe("completed");
      expect(result.value).toBe("ping");
    } finally {
      receiver.close();
    }
  });

  test("refuses direct host worker threads and allows a mediated worker", async () => {
    const originalWorker = Worker;
    expect(() => jl.strict(() => new Worker("process.exit(0)", { eval: true }))).toThrow(jl.UnmediatedCall);
    expect(Worker).toBe(originalWorker);

    const probe = jl.tool({ name: "probe_worker", effect: "read_only" }, async () => {
      const worker = new Worker(
        "const { parentPort } = require('node:worker_threads'); parentPort.postMessage('ok');",
        { eval: true },
      );
      try {
        return await new Promise<string>((resolve, reject) => {
          worker.once("message", (message: unknown) => resolve(String(message)));
          worker.once("error", reject);
        });
      } finally {
        await worker.terminate();
      }
    });
    const result = await jl.strict(() =>
      jl.start(
        async (run) => {
          const handle = await run.call(probe);
          return run.reveal(handle);
        },
        [],
        { journal: jl.journal.memory() },
      ),
    );
    expect(result.status, String(result.error)).toBe("completed");
    expect(result.value).toBe("ok");
    expect(Worker).toBe(originalWorker);
  });

  test("refuses direct host DNS lookups and allows mediated lookups", async () => {
    expect(() =>
      jl.strict(() => {
        dns.lookup("localhost", () => {});
      }),
    ).toThrow(jl.UnmediatedCall);
    expect(() => jl.strict(() => dns.promises.lookup("localhost"))).toThrow(jl.UnmediatedCall);
    const probe = jl.tool({ name: "probe_dns", effect: "read_only" }, async () => {
      const result = await dns.promises.lookup("localhost");
      return result.address;
    });
    const result = await jl.strict(() =>
      jl.start(
        async (run) => {
          const handle = await run.call(probe);
          return run.reveal(handle);
        },
        [],
        { journal: jl.journal.memory() },
      ),
    );
    expect(result.status, String(result.error)).toBe("completed");
    expect(typeof result.value).toBe("string");
  });

  test("a tool can connect while strict mode is active", async () => {
    const { server, port } = await listener();
    try {
      const probe = jl.tool({ name: "probe", effect: "read_only" }, async () => {
        await connect(port);
        return "connected";
      });
      const result = await jl.strict(() =>
        jl.start(
          async (run) => {
            const handle = await run.call(probe);
            return run.reveal(handle);
          },
          [],
          { journal: jl.journal.memory() },
        ),
      );
      expect(result.status, String(result.error)).toBe("completed");
      expect(result.value).toBe("connected");
    } finally {
      server.close();
    }
  });

  test("a model adapter can connect while strict mode is active", async () => {
    const { server, port } = await listener();
    try {
      class NetModel extends jl.Model {
        override target = "test:net";
        override async execute() {
          await connect(port);
          return { text: "ok", stop_reason: "end_turn", model: "test", usage: {} };
        }
      }
      const result = await jl.strict(() =>
        jl.start(
          async (run) => {
            const handle = await run.llm(new NetModel(), [jl.user("hi")]);
            return run.reveal(handle).text;
          },
          [],
          { journal: jl.journal.memory() },
        ),
      );
      expect(result.status, String(result.error)).toBe("completed");
      expect(result.value).toBe("ok");
    } finally {
      server.close();
    }
  });

  test("detached work spawned during an effect is no longer mediated after it ends", async () => {
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    let detached!: Promise<unknown>;
    const probe = jl.tool({ name: "probe_detach", effect: "read_only" }, async () => {
      detached = (async () => {
        await gate;
        return dns.promises.lookup("localhost");
      })();
      return "ok";
    });
    await jl.strict(async () => {
      const result = await jl.start(
        async (run) => {
          const handle = await run.call(probe);
          return run.reveal(handle);
        },
        [],
        { journal: jl.journal.memory() },
      );
      expect(result.status, String(result.error)).toBe("completed");
      release();
      await expect(detached).rejects.toThrow(jl.UnmediatedCall);
    });
  });

  test("work continuing past a deadline loses mediation and is refused by strict mode", async () => {
    let detached: Promise<unknown> | undefined;
    const slow = jl.tool({ name: "slow_deadline", effect: "read_only" }, async () => {
      await new Promise((resolve) => setTimeout(resolve, 60));
      detached = Promise.resolve()
        .then(() => dns.promises.lookup("localhost"))
        .catch((err: unknown) => err);
      return "late";
    });
    await jl.strict(async () => {
      const result = await jl.start(
        async (run) => {
          const handle = await run.call(slow);
          return run.reveal(handle);
        },
        [],
        { journal: jl.journal.memory(), budget: { seconds: 0.02 } },
      );
      expect(result.status).not.toBe("completed");
      await new Promise((resolve) => setTimeout(resolve, 120));
      expect(detached).toBeDefined();
      expect(await detached).toBeInstanceOf(jl.UnmediatedCall);
    });
  });

  test("dns.Resolver instances are guarded too", () => {
    const resolver = new dns.Resolver();
    expect(() =>
      jl.strict(() => {
        resolver.resolve4("localhost", () => {});
      }),
    ).toThrow(jl.UnmediatedCall);
    const promiseResolver = new dns.promises.Resolver();
    expect(() =>
      jl.strict(() => {
        void promiseResolver.resolve4("localhost").catch(() => {});
      }),
    ).toThrow(jl.UnmediatedCall);
  });
});

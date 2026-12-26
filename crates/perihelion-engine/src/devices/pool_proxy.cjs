// Stands on this computer's loopback between the device view and a Simlock
// gateway: the view speaks the hub's iOS protocol and has only a local token,
// the gateway wants the agent token in a header. One line of stdin configures
// it; it ends with stdin. Nothing secret is in its arguments or environment.
const http = require("node:http");
const https = require("node:https");
const PREFIX = "/vendor/serve-sim/helper/";
const LEASE = /^[A-Za-z0-9._-]+$/;

function serve({ gateway, token, local }) {
  const client = gateway.startsWith("https:") ? https : http;
  const upstream = (lease, route, headers) =>
    client.request(new URL("/v1/leases/" + encodeURIComponent(lease) + "/" + route, gateway), {
      headers: { ...headers, authorization: "Bearer " + token },
    });

  const server = http.createServer((request, response) => {
    const url = new URL(request.url, "http://127.0.0.1");
    const found = /^([^/]+)\/stream\.avcc$/.exec(url.pathname.slice(PREFIX.length));
    response.setHeader("access-control-allow-origin", "*");
    if (url.searchParams.get("token") !== local) return response.writeHead(401).end();
    if (!url.pathname.startsWith(PREFIX) || !found || !LEASE.test(found[1]))
      return response.writeHead(404).end();
    const outgoing = upstream(found[1], "stream", {});
    outgoing.on("response", (answer) => {
      const type = answer.headers["content-type"];
      response.writeHead(answer.statusCode, type ? { "content-type": type } : {});
      answer.pipe(response);
      answer.on("error", () => response.destroy());
    });
    outgoing.on("error", () => (response.headersSent ? response.destroy() : response.writeHead(502).end()));
    response.on("close", () => outgoing.destroy());
    outgoing.end();
  });

  server.on("upgrade", (request, socket, head) => {
    socket.on("error", () => socket.destroy());
    const url = new URL(request.url, "http://127.0.0.1");
    const lease = url.searchParams.get("device") || "";
    const protocol = "serve-sim.token." + local;
    const offered = String(request.headers["sec-websocket-protocol"] || "").split(/\s*,\s*/);
    if (url.pathname !== PREFIX + "ws" || !offered.includes(protocol) || !LEASE.test(lease))
      return socket.destroy();
    const outgoing = upstream(lease, "input", {
      connection: "Upgrade",
      upgrade: "websocket",
      "sec-websocket-key": request.headers["sec-websocket-key"],
      "sec-websocket-version": request.headers["sec-websocket-version"],
    });
    outgoing.on("upgrade", (answer, remote, first) => {
      socket.write(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n" +
          "Sec-WebSocket-Accept: " +
          answer.headers["sec-websocket-accept"] +
          "\r\nSec-WebSocket-Protocol: " +
          protocol +
          "\r\n\r\n",
      );
      if (first.length) socket.write(first);
      if (head.length) remote.write(head);
      remote.on("error", () => socket.destroy());
      remote.on("close", () => socket.destroy());
      socket.on("close", () => remote.destroy());
      remote.pipe(socket);
      socket.pipe(remote);
    });
    outgoing.on("response", () => socket.destroy());
    outgoing.on("error", () => socket.destroy());
    socket.on("close", () => outgoing.destroy());
    outgoing.end();
  });

  server.listen(0, "127.0.0.1", () => console.log(server.address().port));
}

let buffer = "";
let started = false;
process.stdin.on("data", (chunk) => {
  buffer += chunk;
  if (!started && buffer.includes("\n")) {
    started = true;
    serve(JSON.parse(buffer.split("\n")[0]));
  }
});
process.stdin.on("end", () => process.exit(0));

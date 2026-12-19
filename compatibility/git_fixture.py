"""Read-only smart HTTP Git endpoint for the disposable Pod or a loopback test."""
import subprocess
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

REPO = "/tmp/review.git"


class GitHandler(BaseHTTPRequestHandler):
    repo = REPO
    environment = None

    def log_message(self, *_):
        pass

    def serve_refs(self, advertise):
        endpoint = "info/refs?service=git-upload-pack" if advertise else "git-upload-pack"
        if self.path != "/review.git/" + endpoint:
            self.send_error(404)
            return
        length = int(self.headers.get("Content-Length", 0))
        if not 0 <= length <= 65536:
            self.send_error(413)
            return
        body = self.rfile.read(length)
        cmd = ["git", "upload-pack", "--stateless-rpc"]
        if advertise:
            cmd.append("--advertise-refs")
        result = subprocess.check_output([*cmd, self.repo], input=body, env=self.environment, timeout=30)
        if advertise:
            result = b"001e# service=git-upload-pack\n0000" + result
        self.send_response(200)
        self.send_header("Content-Type", "application/x-git-upload-pack-" +
                         ("advertisement" if advertise else "result"))
        self.send_header("Content-Length", str(len(result)))
        self.end_headers()
        self.wfile.write(result)

    def do_GET(self):
        self.serve_refs(True)

    def do_POST(self):
        self.serve_refs(False)


if __name__ == "__main__":
    subprocess.run(["git", "init", "--bare", "-b", "main", REPO], check=True)
    ThreadingHTTPServer(("0.0.0.0", 8080), GitHandler).serve_forever()

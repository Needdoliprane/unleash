#!/usr/bin/env python3
"""Private loopback HTTP relay counter, with distinct TCP and HTTP observations."""
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import socket
import threading
import time
from urllib.parse import urlsplit


GENERATION_PATHS = frozenset(('/api/chat', '/api/generate', '/v1/chat/completions',
                              '/v1/completions', '/v1/responses'))
_ALLOWED_CONTENT_TYPES = {
    'application/json': 'application/json',
    'application/json; charset=utf-8': 'application/json; charset=utf-8',
    'application/x-ndjson': 'application/x-ndjson',
    'application/x-ndjson; charset=utf-8': 'application/x-ndjson; charset=utf-8',
    'text/event-stream': 'text/event-stream',
    'text/event-stream; charset=utf-8': 'text/event-stream; charset=utf-8',
    'text/plain': 'text/plain',
    'text/plain; charset=utf-8': 'text/plain; charset=utf-8',
    'application/octet-stream': 'application/octet-stream',
}


def sanitize_content_type(raw_value):
    if not isinstance(raw_value, str):
        return 'application/json'
    if '\r' in raw_value or '\n' in raw_value:
        return 'application/json'
    cleaned = raw_value.strip().lower()
    if cleaned in _ALLOWED_CONTENT_TYPES:
        return _ALLOWED_CONTENT_TYPES[cleaned]
    media_type = cleaned.split(';', 1)[0].strip()
    return _ALLOWED_CONTENT_TYPES.get(media_type, 'application/json')


class RequestCounter:
    def __init__(self, relay_url):
        target = urlsplit(relay_url)
        if target.scheme != 'http' or target.hostname != '127.0.0.1' or not target.port:
            raise ValueError('the audit relay must be an explicit http://127.0.0.1:PORT URL')
        if target.path not in ('', '/') or target.query or target.fragment or target.username:
            raise ValueError('the audit relay URL must contain only its loopback origin')
        self.host, self.port = target.hostname, target.port
        self.lock = threading.Lock()
        self.events = []
        self.connections = 0
        self.requests = 0
        self.generations = 0
        counter = self

        class Server(ThreadingHTTPServer):
            daemon_threads = True

            def get_request(self):
                connection, address = super().get_request()
                with counter.lock:
                    counter.connections += 1
                    counter.events.append({'kind': 'tcp_connection',
                                           'monotonic_ns': time.monotonic_ns()})
                return connection, address

        class Handler(BaseHTTPRequestHandler):
            protocol_version = 'HTTP/1.1'

            def log_message(self, *_):
                pass

            def relay(self):
                path = urlsplit(self.path).path
                with counter.lock:
                    counter.requests += 1
                    generation = path in GENERATION_PATHS
                    counter.generations += int(generation)
                    event = {'kind': 'http_request', 'method': self.command, 'path': path,
                             'generation': generation, 'monotonic_ns': time.monotonic_ns()}
                    counter.events.append(event)
                upstream = http.client.HTTPConnection(counter.host, counter.port, timeout=15)
                try:
                    length = int(self.headers.get('Content-Length', '0'))
                    if length < 0 or length > 1024 * 1024:
                        raise ValueError('unexpected request size in local audit counter')
                    body = self.rfile.read(length) if length else None
                    headers = {key: val for key, val in self.headers.items()
                               if key.lower() not in ('host', 'connection', 'transfer-encoding')}
                    headers['Connection'] = 'close'
                    upstream.request(self.command, self.path, body=body, headers=headers)
                    response = upstream.getresponse()
                    content = response.read(8 * 1024 * 1024 + 1)
                    if len(content) > 8 * 1024 * 1024:
                        raise ValueError('unexpected response size in local audit counter')
                    with counter.lock:
                        event['status'] = response.status
                        event['response_bytes'] = len(content)
                    self.send_response(response.status)
                    safe_ct = sanitize_content_type(response.getheader('Content-Type'))
                    self.send_header('Content-Type', safe_ct)
                    self.send_header('Content-Length', str(len(content)))
                    self.send_header('Connection', 'close')
                    self.end_headers()
                    if self.command != 'HEAD':
                        self.wfile.write(content)
                except Exception as error:
                    with counter.lock:
                        event['relay_error_type'] = type(error).__name__
                    self.send_error(502, 'private audit relay unavailable')
                finally:
                    upstream.close()
                    self.close_connection = True

            do_GET = relay
            do_POST = relay
            do_HEAD = relay
            do_PUT = relay
            do_DELETE = relay
            do_PATCH = relay
            do_OPTIONS = relay

        self.server = Server(('127.0.0.1', 0), Handler)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.url = f'http://127.0.0.1:{self.server.server_port}'
        self.thread.start()

    def snapshot(self):
        with self.lock:
            return {'monotonic_ns': time.monotonic_ns(), 'tcp_connections': self.connections,
                    'http_requests': self.requests, 'generation_requests': self.generations,
                    'events': [event.copy() for event in self.events]}

    def witness_tags(self):
        connection = http.client.HTTPConnection('127.0.0.1', self.server.server_port, timeout=15)
        try:
            connection.request('GET', '/api/tags', headers={'Connection': 'close'})
            response = connection.getresponse()
            content = response.read()
            return response.status, content
        finally:
            connection.close()

    def witness_connection_only(self):
        before = self.snapshot()
        with socket.create_connection(('127.0.0.1', self.server.server_port), timeout=2):
            pass
        deadline = time.monotonic() + 2
        while time.monotonic() < deadline:
            after = self.snapshot()
            if after['tcp_connections'] > before['tcp_connections']:
                return before, after
            time.sleep(0.01)
        raise RuntimeError('private counter did not observe its connection-only witness')

    def close(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=5)

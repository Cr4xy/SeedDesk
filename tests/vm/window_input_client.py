#!/usr/bin/env python3
"""Ordinary toolkit widgets and an offline browser page with no control backdoor: only real widget
callbacks publish observations, and the HTTP server never drives the browser.
"""
import http.server
import json
from pathlib import Path
import sys
import uuid


class Evidence:
    def __init__(self, path):
        self.path = Path(path)
        self.state = {"text": "", "submits": 0, "clicks": 0}

    def write(self, **fields):
        self.state.update(fields)
        temporary = self.path.with_suffix(".tmp")
        temporary.write_text(json.dumps(self.state), encoding="utf-8")  # atomic-write: exempt staged sibling; os.replace publishes it whole
        temporary.replace(self.path)

    def count(self, name):
        self.write(**{name: self.state[name] + 1})


def gtk(evidence):
    import gi
    gi.require_version("Gtk", "3.0")
    from gi.repository import Gtk, GLib
    GLib.set_prgname("window-input-gtk")
    window = Gtk.Window(title="Take Over GTK")
    window.set_default_size(640, 360)
    window.set_decorated(False)
    layout = Gtk.Fixed()
    window.add(layout)
    entry = Gtk.Entry()
    entry.set_size_request(580, 40)
    layout.put(entry, 20, 20)
    button = Gtk.Button(label="Click to record")
    button.set_size_request(200, 40)
    layout.put(button, 20, 80)
    entry.connect("changed", lambda field: evidence.write(text=field.get_text()))
    entry.connect("activate", lambda _: evidence.count("submits"))
    button.connect("clicked", lambda _: evidence.count("clicks"))
    window.connect("destroy", Gtk.main_quit)
    window.show_all()
    entry.grab_focus()
    evidence.write(ready=True)
    Gtk.main()


def qt(evidence):
    from PyQt6.QtWidgets import QApplication, QWidget, QLineEdit, QPushButton
    from PyQt6.QtCore import Qt
    app = QApplication(["window-input-qt"])
    app.setDesktopFileName("window-input-qt")
    window = QWidget()
    window.setWindowFlags(Qt.WindowType.FramelessWindowHint)
    window.setWindowTitle("Take Over Qt")
    window.resize(640, 360)
    entry = QLineEdit(window)
    entry.setGeometry(20, 20, 580, 40)
    button = QPushButton("Click to record", window)
    button.setGeometry(20, 80, 200, 40)
    entry.textChanged.connect(lambda text: evidence.write(text=text))
    entry.returnPressed.connect(lambda: evidence.count("submits"))
    button.clicked.connect(lambda: evidence.count("clicks"))
    window.show()
    entry.setFocus()
    evidence.write(ready=True)
    app.exec()


PAGE = b'''<!doctype html><meta charset="utf-8"><title>Take Over Browser</title>
<style>body{margin:0;height:1800px;background:#f8f0dc}input{position:absolute;left:20px;top:20px;width:580px;height:40px;font-size:22px;box-sizing:border-box}button{position:absolute;left:20px;top:80px;width:200px;height:40px}output{position:absolute;left:20px;top:140px;font:22px sans-serif}</style>
<form><input autofocus aria-label="Test text"><button type="button">Click to record</button><button type="button" id="lock" style="left:240px">Lock pointer</button><output>Ready</output><div id="latency-marker" style="position:absolute;left:20px;top:220px;width:100px;height:100px;background:rgb(17,31,47)"></div></form>
<script>
const field=document.querySelector('input'), out=document.querySelector('output');
const page=location.pathname, load=__SEEDDESK_NAVIGATION__;
let submits=0,clicks=0,serial=0,moved=0,keys=[],wheels=[],position=null;
function record(){out.textContent=field.value+' / submitted '+submits+' / clicked '+clicks;
out.style.background=(field.value==='Sequence caf\\u00e9 \\u03bb'&&submits===2&&clicks===2)?'#20c060':'transparent';
fetch('/event',{method:'POST',body:JSON.stringify({page,load,serial:++serial,text:field.value,submits,clicks,viewport_height:innerHeight,scroll_y:scrollY,ready:true,locked:!!document.pointerLockElement,moved,keys,wheels,position,focused:document.hasFocus(),field_focused:document.activeElement===field,selection_start:field.selectionStart,selection_end:field.selectionEnd})});}
document.onkeydown=e=>{keys.push({key:e.key,code:e.code});keys=keys.slice(-24);record()};
field.oninput=record;field.onfocus=record;field.onselect=record;
document.onkeyup=record;document.addEventListener('pointerup',record);
document.querySelector('form').onsubmit=e=>{e.preventDefault();submits++;document.querySelector('#latency-marker').style.background=submits%2?'rgb(19,211,73)':'rgb(223,37,181)';record()};
document.querySelector('button').onclick=()=>{clicks++;record()};
document.querySelector('#lock').onclick=()=>field.requestPointerLock();
document.onpointerlockchange=record;
document.onmousemove=e=>{position={x:e.clientX,y:e.clientY};if(document.pointerLockElement){moved+=Math.abs(e.movementX)+Math.abs(e.movementY)}record()};
document.addEventListener('wheel',e=>{wheels.push({x:e.clientX,y:e.clientY,dx:e.deltaX,dy:e.deltaY});wheels=wheels.slice(-8);record()},{passive:true});
window.onload=record;
window.onscroll=record;
// Focusing the address bar takes the keyboard from this page without any
// event of its own, so publish the handover the navigation waits on.
window.onblur=record;
window.onfocus=record;
</script>'''

# No caret, focusable widget, timer or external resource on the quiet page.
# The animated variant never becomes globally still. Publishing the keyboard
# focus paints nothing, and a navigation away from here starts by taking it.
OBSERVATION_PAGE = b'''<!doctype html><title>Take Over Observation</title>
<style>body{margin:0;background:#f8f0dc}div{width:120px;height:120px;background:#2040c0}
@keyframes pulse{from{background:#2040c0}to{background:#c04020}}</style><div></div>
<script>
let serial=0;
const page=location.pathname, load=__SEEDDESK_NAVIGATION__;
function record(){fetch('/event',{method:'POST',body:JSON.stringify({page,load,serial:++serial,ready:true,viewport_height:innerHeight,focused:document.hasFocus()})});}
if(location.pathname==='/animated')document.querySelector('div').style.animation='pulse .6s linear infinite alternate';
window.onload=record;window.onblur=record;window.onfocus=record;
document.addEventListener('pointerup',record);
</script>'''


def browser_server(evidence):
    """The page's server: it records what the document the latest navigation
    loaded says about itself, and nothing any other document says."""
    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            if self.path not in ("/", "/form", "/quiet", "/animated"):
                self.send_error(404)
                return
            # Allocate the document before serving it. A late POST from the
            # previous document at this SAME path cannot claim the new load,
            # regardless of which document happens to report first.
            load = uuid.uuid4().hex
            evidence.write(location=self.path, load=load, serial=0, ready=False,
                focused=None, field_focused=False, selection_start=None,
                selection_end=None, text="", submits=0, clicks=0)
            template = OBSERVATION_PAGE if self.path in ("/quiet", "/animated") else PAGE
            page = template.replace(b"__SEEDDESK_NAVIGATION__", json.dumps(load).encode())
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(page)))
            self.end_headers()
            self.wfile.write(page)

        def do_POST(self):
            try:
                length = int(self.headers.get("Content-Length", "0"))
                if not 0 < length <= 4096:
                    raise ValueError("unbounded callback")
                fields = json.loads(self.rfile.read(length))
                if not isinstance(fields, dict) or type(fields.get("serial")) is not int:
                    raise ValueError("invalid callback serial")
            except (ValueError, UnicodeError):
                self.send_error(400)
                return
            state = evidence.state
            # A serial orders callbacks only within the exact server-issued
            # document. Merely speaking first after GET conveys no authority.
            if (fields.get("page") == state.get("location")
                    and fields.get("load") == state.get("load")
                    and isinstance(state.get("load"), str)
                    and fields["serial"] > state.get("serial", 0)):
                evidence.write(**fields)
            self.send_response(204)
            self.end_headers()

    return http.server.HTTPServer(("127.0.0.1", 0), Handler)


def browser(evidence):
    server = browser_server(evidence)
    evidence.write(port=server.server_port)
    server.serve_forever()


if __name__ == "__main__":
    {"gtk": gtk, "qt": qt, "browser": browser}[sys.argv[1]](Evidence(sys.argv[2]))

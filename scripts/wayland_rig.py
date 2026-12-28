"""Headless Wayland rig for native checks: sway (wlroots, like Hyprland), a
virtual keyboard, and fcitx5 with the requested input methods. Nothing reaches
a real screen. Used by check-ime-native.py and check-external-link-native.py.
Needs: sway, wtype, wlrctl, grim, fcitx5, gdbus, dbus-launch."""
import json, os, shutil, subprocess, tempfile, time
import socket, struct
from pathlib import Path


def wayland_request(connection, obj, opcode, payload=b''):
    header = struct.pack('=II', obj, ((len(payload) + 8) << 16) | opcode)
    connection.sendall(header + payload)


def keep_pointer(env):
    """Keep pointer capability on the headless seat between wlrctl calls."""
    connection = socket.socket(socket.AF_UNIX)
    connection.settimeout(5)
    display, registry, manager, pointer, ready = range(1, 6)
    interface = b'zwlr_virtual_pointer_manager_v1\0'

    def request(obj, opcode, payload):
        wayland_request(connection, obj, opcode, payload)

    try:
        connection.connect(str(Path(env['XDG_RUNTIME_DIR']) / env['WAYLAND_DISPLAY']))
        with connection.makefile('rb') as events:
            request(display, 1, struct.pack('=I', registry))  # wl_display.get_registry
            while header := events.read(8):
                obj, word = struct.unpack('=II', header)
                opcode = word & 0xffff
                payload = events.read((word >> 16) - 8)
                if (obj, opcode) == (registry, 0):  # wl_registry.global
                    name, length = struct.unpack_from('=II', payload)
                    if payload[8:8 + length] != interface:
                        continue
                    padded = interface + b'\0' * (-len(interface) % 4)
                    request(registry, 0, struct.pack('=II', name, length) + padded
                            + struct.pack('=II', 1, manager))  # wl_registry.bind
                    request(manager, 0, struct.pack('=II', 0, pointer))  # create_virtual_pointer
                    request(display, 0, struct.pack('=I', ready))  # wl_display.sync
                elif (obj, opcode) == (ready, 0):
                    return connection
                elif (obj, opcode) == (display, 0):  # wl_display.error
                    break
        raise RuntimeError('Could not create a persistent Wayland virtual pointer')
    except Exception:
        connection.close()
        raise


class Rig:
    """Headless sway + a virtual keyboard + fcitx5 with the input methods."""

    def __init__(self, root, width, input_methods=(), path_prefix=None, output_scale=None,
                 floating=False, persistent_pointer=False, audio_sink=False,
                 bare_floating=False, runtime_parent=None):
        """output_scale: a (fractional) output scale such as 1.3; floating: every
        window floats with client-side decorations (sway's `border csd`, as on
        GNOME, which has no server decorations), so sway follows the client's
        window geometry instead of tiling the window to the output. A
        [width, height] value also sets that logical window size once, smaller
        than the output, so sway never clamps it. persistent_pointer keeps the
        seat's pointer capability present for mouse input between commands.
        audio_sink installs a paced ALSA file+null capture sink under the
        isolated HOME so audio output can be verified without sound hardware."""
        self.root = root
        self.pointer = None
        self.output_size = (width, 768)
        self.audio_capture = None
        self.run = Path(tempfile.mkdtemp(prefix='okime-', dir=runtime_parent))
        cfg = root / 'home' / '.config'
        (cfg / 'fcitx5').mkdir(parents=True, exist_ok=True)
        if audio_sink:
            self.audio_capture = root / 'audio-sink.raw'
            sink_script = root / 'audio-sink.py'
            sink_script.write_text(
                'import sys, time\n'
                'out = open(sys.argv[1], "ab")\n'
                'rate = 48000 * 2 * 2\n'
                'chunk = 1920\n'
                'start = time.monotonic()\n'
                'total = 0\n'
                'try:\n'
                '    while True:\n'
                '        data = sys.stdin.buffer.read(chunk)\n'
                '        if not data:\n'
                '            break\n'
                '        out.write(data)\n'
                '        out.flush()\n'
                '        total += len(data)\n'
                '        target = start + total / rate\n'
                '        now = time.monotonic()\n'
                '        if target > now:\n'
                '            time.sleep(target - now)\n'
                'finally:\n'
                '    out.close()\n',
                encoding='utf-8',
            )
            (root / 'home' / '.asoundrc').write_text(
                'pcm.verify_file {\n'
                '    type file\n'
                '    slave.pcm "null"\n'
                f'    file "|python3 {sink_script} {self.audio_capture}"\n'
                '    format "raw"\n'
                '}\n'
                'pcm.!default {\n'
                '    type plug\n'
                '    slave {\n'
                '        pcm "verify_file"\n'
                '        format S16_LE\n'
                '        rate 48000\n'
                '        channels 2\n'
                '    }\n'
                '    hint {\n'
                '        show on\n'
                '        description "Verify audio sink"\n'
                '    }\n'
                '}\n',
                encoding='utf-8',
            )
        conf = f'output HEADLESS-1 resolution {width}x768\ndefault_border none\n'
        if output_scale is not None:
            conf += f'output HEADLESS-1 scale {float(output_scale)}\n'
        if bare_floating:
            # Server-decorated floating windows without any compositor border.
            conf += 'default_floating_border none\n'
        if floating:
            size = f', resize set {int(floating[0])} {int(floating[1])}' if isinstance(floating, (list, tuple)) else ''
            conf += f'for_window [app_id=".*"] floating enable, border csd{size}\n'
        conf += 'for_window [title="^VerifyDragSource$"] floating enable, border none, move position 0 0\n'
        (root / 'sway.conf').write_text(conf)
        env = {k: v for k, v in os.environ.items() if k not in ('DISPLAY', 'WAYLAND_DISPLAY')}
        env.update(HOME=str(root / 'home'), XDG_CONFIG_HOME=str(cfg), XDG_RUNTIME_DIR=str(self.run),
                   XDG_DATA_HOME=str(root / 'home' / 'share'), XDG_CACHE_HOME=str(root / 'home' / 'cache'),
                   XDG_STATE_HOME=str(root / 'home' / 'state'), WLR_BACKENDS='headless',
                   WLR_RENDERER='pixman', WLR_LIBINPUT_NO_DEVICES='1', LANG='C.UTF-8')
        if path_prefix:
            env['PATH'] = f'{path_prefix}:{env["PATH"]}'
        # A private bus can auto-start gvfsd. Its FUSE mount under
        # XDG_RUNTIME_DIR can outlive the bus and block slot recycling.
        env['GVFS_DISABLE_FUSE'] = '1'
        for line in subprocess.run(['dbus-launch', '--sh-syntax'], env=env, capture_output=True,
                                   text=True).stdout.splitlines():
            if line.startswith('DBUS_SESSION_BUS_ADDRESS='):
                env['DBUS_SESSION_BUS_ADDRESS'] = line.split('=', 1)[1].strip("';")
            if line.startswith('DBUS_SESSION_BUS_PID='):
                self.dbus_pid = int(line.split('=', 1)[1].strip("';"))
        self.procs = [subprocess.Popen(['sway', '-c', str(root / 'sway.conf')], env=env,
                                       stdout=open(root / 'sway.log', 'w'), stderr=subprocess.STDOUT)]
        for _ in range(40):
            time.sleep(.25)
            socks = [p.name for p in self.run.iterdir() if p.name.startswith('wayland-') and not p.name.endswith('.lock')]
            if socks:
                break
        if not socks:
            self.close()
            raise RuntimeError(f'Headless sway did not start; see {root / "sway.log"}')
        env['WAYLAND_DISPLAY'] = socks[0]
        # swaymsg finds sway only through SWAYSOCK.
        for _ in range(20):
            ipc = [p for p in self.run.iterdir() if p.name.startswith('sway-ipc.')]
            if ipc:
                env['SWAYSOCK'] = str(ipc[0])
                break
            time.sleep(.25)
        self.env = env
        if persistent_pointer:
            try:
                self.pointer = keep_pointer(env)
            except Exception:
                self.close()
                raise
        # Headless sway has no keyboard; the input method's grab needs one with a keymap.
        self.procs.append(subprocess.Popen(['wtype', '-s', '3600000', '-k', 'F24'], env=env))
        time.sleep(.5)
        # Acceptance scenarios without IME need only the virtual keyboard.
        if input_methods is None:
            return
        self.procs.append(subprocess.Popen(['fcitx5', '--disable', 'notificationitem', '-r'], env=env,
                                           stdout=open(root / 'fcitx5.log', 'w'), stderr=subprocess.STDOUT))
        time.sleep(4)
        items = ', '.join(f"('{im}', '')" for im in ['keyboard-us', *input_methods])
        subprocess.run(['gdbus', 'call', '--session', '--dest', 'org.fcitx.Fcitx5', '--object-path', '/controller',
                        '--method', 'org.fcitx.Fcitx.Controller1.SetInputMethodGroupInfo', 'Default', 'us',
                        f'[{items}]'], env=env, check=True, capture_output=True)

    def keys(self, *names, mods=()):
        args = []
        for m in mods:
            args += ['-M', m]
        for n in names:
            args += ['-k', n]
        for m in reversed(mods):
            args += ['-m', m]
        subprocess.run(['wtype', *args], env=self.env, check=True)
        time.sleep(.2)

    def start_key_sequence(self, sequence, mods):
        """Keep one virtual keyboard and its modifiers active through pauses."""
        args = []
        for mod in mods:
            args += ['-M', mod]
        for item in sequence:
            args += ['-s', str(item)] if isinstance(item, int) else ['-k', item]
        for mod in reversed(mods):
            args += ['-m', mod]
        process = subprocess.Popen(['wtype', *args], env=self.env)
        self.procs.append(process)
        return process

    def text(self, word):
        for ch in word:
            subprocess.run(['wtype', ch], env=self.env, check=True)
            time.sleep(.12)
        time.sleep(.8)

    def im(self, name):
        for _ in range(10):
            if subprocess.run(['fcitx5-remote', '-s', name], env=self.env).returncode == 0:
                break
            time.sleep(1)
        time.sleep(.4)
        return subprocess.run(['fcitx5-remote', '-n'], env=self.env, capture_output=True, text=True).stdout.strip()

    def move_pointer(self, x, y):
        """Move the virtual pointer to a fixed output pixel."""
        wlr = lambda *a: subprocess.run(['wlrctl', 'pointer', *map(str, a)], env=self.env, check=True)
        wlr('move', -10000, -10000)
        wlr('move', x, y)

    def move_pointer_direct(self, x, y):
        """Move to an output pixel without first passing through the top-left corner."""
        if self.pointer is None:
            raise ValueError('hover_direct requires rig.persistent_pointer')
        now = int(time.monotonic() * 1000) & 0xffffffff
        wayland_request(self.pointer, 4, 1, struct.pack('=IIIII', now, x, y, *self.output_size))
        wayland_request(self.pointer, 4, 4)  # frame

    def click(self, x, y, hold=None, count=1):
        """A left click at output pixel (x, y), optionally with a modifier held.
        `count` > 1 sends that many presses back to back without moving, so the
        app sees one double/triple click (#4162)."""
        self.move_pointer(x, y)
        time.sleep(.3)
        holder = subprocess.Popen(['wtype', '-M', hold, '-s', '2500', '-m', hold], env=self.env) if hold else None
        time.sleep(.6 if hold else 0)
        for _ in range(count):
            subprocess.run(['wlrctl', 'pointer', 'click', 'left'], env=self.env, check=True)
        if holder:
            holder.wait(timeout=10)
        time.sleep(.6)

    def external_text_drop(self, x, y, text):
        """Start a real selection drag without a mouse move in the destination."""
        source = Path(__file__).with_name('verify_drag_source.py')
        proc = subprocess.Popen(['python3', source, text], env=dict(self.env, GDK_BACKEND='wayland'))
        try:
            for _ in range(50):
                time.sleep(.1)
                tree = subprocess.check_output(['swaymsg', '-t', 'get_tree'], env=self.env)
                if b'VerifyDragSource' in tree:
                    break
                if proc.poll() is not None:
                    raise RuntimeError('GTK drag source exited early')
            else:
                raise RuntimeError('GTK drag source did not map')
            self.drag(120, 60, x, y, press_delay=.15)
        finally:
            proc.terminate()
            proc.wait(timeout=5)

    def drag(self, x1, y1, x2, y2, *, press_delay=0):
        """Move with the left button held on one Wayland virtual pointer."""
        pointer = self.pointer or keep_pointer(self.env)

        def send(opcode, *args):
            wayland_request(pointer, 4, opcode, struct.pack('=Iii', now(), *args))
            wayland_request(pointer, 4, 4)  # frame

        def now():
            return int(time.monotonic() * 1000) & 0xffffffff

        try:
            self.move_pointer(x1, y1)
            time.sleep(.15)
            send(2, 0x110, 1)  # BTN_LEFT pressed
            try:
                if press_delay:
                    time.sleep(press_delay)
                x, y = x1, y1
                for step in range(1, 9):
                    next_x = x1 + (x2 - x1) * step // 8
                    next_y = y1 + (y2 - y1) * step // 8
                    send(0, (next_x - x) * 256, (next_y - y) * 256)
                    x, y = next_x, next_y
                    time.sleep(.05)
            finally:
                send(2, 0x110, 0)  # BTN_LEFT released
        finally:
            if pointer is not self.pointer:
                pointer.close()
        time.sleep(.6)

    def scroll(self, x, y, dy):
        """A wheel scroll of dy (positive = down) with the pointer at (x, y)."""
        self.move_pointer(x, y)
        time.sleep(.3)
        subprocess.run(['wlrctl', 'pointer', 'scroll', str(dy), '0'], env=self.env, check=True)
        time.sleep(.6)

    def mouse_history(self, direction):
        """Press and release BTN_SIDE or BTN_EXTRA at the current pointer."""
        button = {'back': 0x113, 'forward': 0x114}[direction]
        pointer = self.pointer or keep_pointer(self.env)
        try:
            for state in (1, 0):
                stamp = int(time.monotonic() * 1000) & 0xffffffff
                wayland_request(pointer, 4, 2, struct.pack('=III', stamp, button, state))
                wayland_request(pointer, 4, 4)  # frame
        finally:
            if not self.pointer:
                pointer.close()

    def right_click(self, x, y):
        """A right click at output pixel (x, y)."""
        self.move_pointer(x, y)
        time.sleep(.3)
        subprocess.run(['wlrctl', 'pointer', 'click', 'right'], env=self.env, check=True)
        time.sleep(.6)

    def window(self):
        """The focused (else first) application window as sway sees it, in
        logical output coordinates: `rect` (placement), `window_rect` and
        `geometry` (the client's xdg window geometry as sway applied it)."""
        tree = json.loads(subprocess.run(['swaymsg', '-t', 'get_tree'], env=self.env, check=True,
                                         capture_output=True, text=True).stdout)
        views, stack = [], [tree]
        while stack:
            node = stack.pop()
            if node.get('pid') and node.get('type') in ('con', 'floating_con'):
                views.append(node)
            stack += node.get('nodes', []) + node.get('floating_nodes', [])
        if not views:
            return None
        view = next((v for v in views if v.get('focused')), views[0])
        return {k: view.get(k) for k in ('app_id', 'name', 'type', 'rect', 'window_rect', 'geometry', 'deco_rect')}

    def window_point(self, anchor, offset):
        """Output pixel relative to the current window's frame on a scale-1 rig."""
        frame = self.window()['rect']
        ax, ay = anchor
        ox, oy = offset
        return (frame['x'] + int(ax * frame['width']) + ox,
                frame['y'] + int(ay * frame['height']) + oy)

    def shot(self, path):
        time.sleep(.4)
        subprocess.run(['grim', str(path)], env=self.env, check=True)
        return path

    def close(self):
        if self.pointer is not None:
            self.pointer.close()
        for p in reversed(self.procs):
            if p.poll() is None:
                p.terminate()
                try:
                    p.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    p.kill()
                    p.wait()
        if getattr(self, 'dbus_pid', None):
            subprocess.run(['kill', str(self.dbus_pid)])
        shutil.rmtree(self.run, ignore_errors=True)

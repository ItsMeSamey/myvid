#!/usr/bin/env python3
"""Actual Wayland wheel path via private Xvfb nested MyWM/XTest fixture.

Winit's X11 backend emits a wheel delta for both XTest button press and
release. Ten injected clicks generate twenty native 120-unit detents.
We check both the actual wire angle sum and application volume, so this
known fixture quirk cannot silently weaken or double the acceptance test.
"""
import json, os, pathlib, socket, subprocess, sys, time
rt = pathlib.Path(os.environ['XDG_RUNTIME_DIR'])
binary, clip = sys.argv[1:]
wheel = os.environ['MYWM_FIXTURE_WHEEL']
def ipc(action, **args):
    with socket.socket(socket.AF_UNIX,socket.SOCK_STREAM) as s:
        s.settimeout(3);s.connect(os.environ['MYWM_FIXTURE_CTL'])
        s.sendall(json.dumps(dict(action=action,**args)).encode()+b'\n')
        reply=json.loads(s.makefile().readline());assert reply['ok'],reply
        return reply['result']
def wait(f,seconds=12):
    until=time.monotonic()+seconds
    while time.monotonic()<until:
        x=f()
        if x:return x
        time.sleep(.05)
    raise RuntimeError('timeout')
def live():
    return float(next(r.split('=',1)[1] for r in ipc('settings') if r.startswith('mouse_scroll_multiplier =')))
log=rt/'myvid-wheel.log'
configured=float(os.environ.get('MYVID_FIXTURE_WHEEL_FACTOR','2.5'))
# Positive round-to-nearest follows MyWM's Rust full-detent wire rounding.
wire=int(configured*120+.5)
factor=int(wire*(1_000_000/120)+.5)
native_only=os.environ.get('MYVID_TEST_NATIVE_ONLY')=='1'
midpoint=os.environ.get('MYVID_WHEEL_TEST_MIDPOINT')=='1'
env=dict(os.environ,XDG_CURRENT_DESKTOP='mywm',XDG_SESSION_DESKTOP='mywm',
         MYVID_WHEEL_TEST='1',MYVID_WHEEL_TEST_NATIVE='1',MYVID_WHEEL_EXPECT_FACTOR=str(factor),MYVID_WHEEL_TEST_NATIVE_ONLY='1' if native_only else '0')
before={w['id'] for w in ipc('windows')}
with log.open('w') as stream:
    p=subprocess.Popen([binary,'--self-test',clip],env=env,stdout=stream,stderr=subprocess.STDOUT)
    try:
        wait(lambda:'WHEEL_READY up20' in log.read_text(),seconds=18)
        # Qt can replace a provisional startup surface during initial GL
        # map. Resolve the live toplevel only after the player is ready.
        time.sleep(.25)
        window=wait(lambda:next((w for w in ipc('windows') if w['id'] not in before and w.get('rect')),None))
        ipc('focus',id=window['id']);time.sleep(.25)
        x,y,w,h=window['rect'];point=[str(x+w//2),str(y+h//2)]
        if os.environ.get('MYVID_TEST_REJECTED_FILE')=='1':
            config=pathlib.Path(os.environ['XDG_CONFIG_HOME'])/'mywm/input.conf'
            assert os.environ.get('MYVID_ISOLATED_TEST')=='1'
            assert config.resolve().is_relative_to(rt.parent.resolve())
            replacement=config.with_suffix('.invalid')
            replacement.write_text('mouse_scroll_multiplier = invalid\n')
            os.replace(replacement,config);time.sleep(.65)
            assert abs(live()-configured)<1e-8
        if midpoint:
            subprocess.check_call([wheel,*point,'4','1'])
            wait(lambda:f'WHEEL_NATIVE_MID up angle={wire*2} volume=10' in log.read_text())
            subprocess.check_call([wheel,*point,'4','9'])
        else:subprocess.check_call([wheel,*point,'4','10'])
        wait(lambda:'WHEEL_READY down20' in log.read_text())
        if os.environ.get('MYVID_TEST_REJECTED_FILE')=='1':
            # The real socket's pathname can be temporarily unavailable.
            # A newly created same-UID listener is not the Wayland server.
            ctl=pathlib.Path(os.environ['MYWM_FIXTURE_CTL'])
            assert ctl.resolve().is_relative_to(rt.resolve()) and ctl.is_socket()
            parked=ctl.with_suffix('.parked')
            os.rename(ctl,parked)
            try:
                with socket.socket(socket.AF_UNIX,socket.SOCK_STREAM) as fake:
                    fake.bind(str(ctl));fake.listen(1)
                    config.write_text('mouse_scroll_multiplier = 1\n')
                    time.sleep(.65)
                    subprocess.check_call([wheel,*point,'5','10'])
                    wait(lambda:'WHEEL_NATIVE_RETURN angle=0 volume=0' in log.read_text())
            finally:
                ctl.unlink(missing_ok=True);os.rename(parked,ctl)
            assert abs(live()-configured)<1e-8
        elif midpoint:
            subprocess.check_call([wheel,*point,'5','1'])
            wait(lambda:f'WHEEL_NATIVE_MID down angle={wire*18} volume=90' in log.read_text())
            subprocess.check_call([wheel,*point,'5','9'])
        else:
            subprocess.check_call([wheel,*point,'5','10'])
        if factor!=1_000_000 and not native_only:
            wait(lambda:'WHEEL_READY live3.3' in log.read_text())
            assert abs(live()-configured)<1e-8
            ipc('adjust_setting',index=2,delta=round((3.3-live())*10))
            assert abs(live()-3.3)<1e-8
        assert p.wait(timeout=10)==0
        assert 'WHEEL_SELFTEST PASS' in log.read_text()
        print(log.read_text(),flush=True)
    finally:
        if p.poll() is None:
            p.terminate()
            try:p.wait(timeout=3)
            except subprocess.TimeoutExpired:p.kill();p.wait(timeout=3)
        if p.returncode:
            print(log.read_text(),file=sys.stderr)

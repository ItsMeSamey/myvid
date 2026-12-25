#!/usr/bin/env python3
"""Generate only three silent synthetic clips inside an approved private RAM root.
The separate guarded Wayland runner owns playback and all sandbox/runtime setup.
"""
import pathlib, subprocess, sys
root=pathlib.Path(sys.argv[1])
assert root.is_absolute() and root.is_dir() and not root.is_symlink()
assert str(root.resolve())==str(root) and str(root).startswith('/dev/shm/')
cases=[('encoded-red.mkv','red',320,120,'pad=320:180:0:30:black'),
       ('encoded-green.mkv','green',320,120,'pad=320:180:0:30:black'),
       ('external-blue.mkv','blue',320,160,'null')]
for name,color,w,h,filter_ in cases:
    out=root/name
    assert not out.exists() and not out.is_symlink()
    subprocess.run(['ffmpeg','-nostdin','-hide_banner','-loglevel','error','-n','-f','lavfi','-i',f'color=c={color}:s={w}x{h}:r=30','-vf',filter_,'-t','20','-an','-c:v','ffv1','-pix_fmt','yuv420p','-threads','1',str(out)],check=True)

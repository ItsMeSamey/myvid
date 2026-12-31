"""Synthetic presentation parity on surfaceless Mesa. Requires ModernGL for QA only.

Pass a previous native_video.frag as an argument for exact A/B and timings.
"""
import os
from pathlib import Path
import statistics
import sys
import time

os.environ.update(LIBGL_ALWAYS_SOFTWARE="1", GALLIUM_DRIVER="llvmpipe",
                  LP_NUM_THREADS="1", MESA_SHADER_CACHE_DISABLE="true")
import moderngl as gl

root = Path(__file__).resolve().parents[1] / "shaders"
ctx = gl.create_standalone_context(backend="egl", require=330)
assert "llvmpipe" in ctx.info["GL_RENDERER"]
print(ctx.info["GL_RENDERER"])
width, height = 640, 360
target = ctx.simple_framebuffer((width, height), components=4)
target.use()
ctx.disable_direct(0x0BD0)  # GL_DITHER, like the player
textures = []


def bind(unit, size, channels, data):
    tex = ctx.texture(size, channels, bytes(data))
    tex.repeat_x = tex.repeat_y = False
    tex.filter = (gl.LINEAR, gl.LINEAR)
    tex.use(unit)
    textures.append(tex)
    return tex


def shader(path, neutral):
    def source(file, flags=""):
        text = file.read_text()
        return text.replace("#version 330 core", "#version 330 core\n#define MYVID_RENDER_PASS 0\n" + flags)
    flags = "#define MYVID_PRESENTATION_ONLY 1\n"
    if neutral:
        flags += "#define MYVID_NEUTRAL_COLOR 1\n"
    program = ctx.program(vertex_shader=source(root / "native_video.vert"),
                          fragment_shader=source(path, flags))
    return ctx.vertex_array(program, [])


def configure(vao, layout, axis, queue, enabled, levels):
    rect = (0., .25, 1., .5) if axis == 1 else (.25, 0., .5, 1.)
    args = dict(rgbFrame=0, planeY=0, planeUV=1, planeV=2, backdrop=3, embeddedState=9,
                videoRect=rect, sourceRect=(0., 0., 1., 1.), targetPixels=(width, height),
                pixelLayout=layout, flipVideo=1, externalEdgeAxis=axis, externalEdgeReady=enabled,
                embeddedEnabled=enabled, ambientStrength=.8, outputQuantization=1./levels,
                compactGrid=(8, 4), compactSize=(8, 4), compactMode=queue,
                overlayStrength=float(queue), overlayRect=(.75, 0., .25, 1.), overlayRadiusPx=8.,
                brightness=.03, contrast=.96, saturation=.83, gammaValue=1.12, hue=.1,
                yuvMatrix=(1., 1., 1., 0., -.187, 1.856, 1.575, -.468, 0.),
                yuvScale=(1., 1., 1.), yuvOffset=(0., 128/255, 128/255))
    for name, value in args.items():
        if name in vao.program:
            vao.program[name].value = value


def draw(vao):
    vao.render(vertices=3)
    return target.read(components=4)


def benchmark(programs):
    times = [[], []]
    for i in range(8):
        for j in (i % 2, 1 - i % 2):
            ctx.finish()
            start = time.perf_counter()
            for _ in range(5):
                programs[j].render(vertices=3)
            ctx.finish()
            times[j].append((time.perf_counter() - start) * 200)
    print("median ms per frame (baseline, current)", *(round(statistics.median(t), 3) for t in times))


def check_falloff(vao, state):
    # Read float output to observe the shader's actual 10-bit codes before
    # any 8-bit framebuffer rounding. Flat strips isolate gain and dither.
    from array import array
    from math import floor, ceil

    def smooth(t):
        t = min(1., max(0., t))
        return t*t*(3.-2.*t)

    def expected(code, distance, levels):
        t = distance / 90
        broad = smooth((90-12)/(96-12))
        end = .8 * (.90 - .55*broad)
        gain = 1. - (1.-end)*smooth(t) + .18*(1.-end)*broad*smooth((t-.55)/.45)
        v = code/255
        linear = v/12.92 if v < .04045 else ((v+.055)/1.055)**2.4
        linear *= gain**3
        return levels * (12.92*linear if linear < .0031308 else 1.055*linear**(1/2.4)-.055)

    output = ctx.simple_framebuffer((width, height), components=4, dtype="f4")
    output.use()
    for code in (0, 7, 64, 206):
        state.write(bytes(([0]*8 + [code, code, code, 255]*80)*4))
        for levels in (255, 1023):
            configure(vao, 0, 1, 0, 1, levels)
            vao.render(vertices=3)
            values = array("f", output.read(components=4, dtype="f4", viewport=(0, 0, width, 82)))
            for y in range(82):
                ref = expected(code, 89.5-y, levels)
                start = y*width*4
                row = values[start:start+width*4]
                assert row[0::4] == row[1::4] == row[2::4]
                codes = [round(v*levels) for v in row[::4]]
                assert min(codes) >= floor(ref-.001) and max(codes) <= ceil(ref+.001)
                assert abs(sum(codes)/width - ref) < .035, (levels, code, y, ref)
                if code == 0:
                    assert max(codes) == 0
    target.use()
    output.release()


def run():
    paths = [Path(sys.argv[1])] if len(sys.argv) > 1 else []
    paths.append(root / "native_video.frag")
    programs = [[shader(path, neutral) for path in paths] for neutral in (True, False)]
    bind(1, (80, 45), 2, [128, 128] * (80 * 45))
    bind(2, (80, 45), 1, [128] * (80 * 45))
    bind(3, (8, 4), 3, [91, 128, 128] * 32)
    state = bind(9, (82, 4), 4, [0] * (82 * 4 * 4))
    bind(0, (160, 90), 3, [0] * (160 * 90 * 3))
    check_falloff(programs[0][-1], state)
    count = 0
    for layout in (0, 1, 2):
        pixels = bytearray()
        for y in range(90):
            for x in range(160):
                v = 0 if min(y, 89-y) < 12 else (x*13 + y*7) % 255
                pixels.extend((v, v//2, v//4) if not layout else (v,))
        bind(0, (160, 90), 3 if not layout else 1, pixels)
        for axis, baked, enabled in ((1, False, 1), (2, False, 1), (1, True, 1), (2, False, 0)):
            strip = bytearray()
            for row in range(4):
                for x in range(82):
                    v = 3 + (x*7 + row*5) % 94
                    if x < 2:
                        strip.extend((12, 0, 24, 0) if baked and x == 0 and row < 2 else (0,)*4)
                    else:
                        strip.extend((v, 128, 128, 255) if layout else (v, v//2, v//3, 255))
            state.write(strip)
            for pair in programs:
                for levels in (255, 1023):
                    frames = []
                    for queue in (0, 1, 0):
                        for vao in pair:
                            configure(vao, layout, axis, queue, enabled, levels)
                        frame = draw(pair[-1])
                        if len(pair) == 2:
                            assert draw(pair[0]) == frame, (layout, axis, baked, enabled, levels, queue)
                        frames.append(frame)
                        count += 1
                    assert frames[0] == frames[2] and frames[0] != frames[1]
                    for row in range(height):
                        start = row * width * 4
                        end = start + width * 3
                        assert frames[0][start:end] == frames[1][start:end]
                    if len(pair) == 2 and pair is programs[0] and layout == 1 and enabled and not baked and levels == 255:
                        print("NV12 axis", axis)
                        benchmark(pair)
    print(count, "presentation frames passed")


if __name__ == "__main__":
    run()

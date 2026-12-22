// Standalone diagnostics only. Never linked into the production player.
#include <QApplication>
#include <QOpenGLFunctions>
#include <QOpenGLWidget>
#include <QTimer>
#include <QSurfaceFormat>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <dlfcn.h>
#include <thread>

class GlProbe final : public QOpenGLWidget, protected QOpenGLFunctions {
  bool reported = false;
  int hold;
 public:
  explicit GlProbe(int duration) : hold(duration) {
    QSurfaceFormat format;
    format.setDepthBufferSize(0);
    format.setStencilBufferSize(0);
    format.setSamples(0);
    setFormat(format);
    setUpdateBehavior(QOpenGLWidget::PartialUpdate);
  }
 protected:
  void initializeGL() override { initializeOpenGLFunctions(); }
  void paintGL() override {
    glClearColor(0.2f, 0.3f, 0.4f, 1.f);
    glClear(GL_COLOR_BUFFER_BIT);
    if (reported) return;
    reported = true;
    const auto *renderer = reinterpret_cast<const char *>(glGetString(GL_RENDERER));
    std::printf("READY qt-gl %s viewport=%dx%d\n", renderer ? renderer : "unknown",
                qRound(width() * devicePixelRatioF()), qRound(height() * devicePixelRatioF()));
    std::fflush(stdout);
    QTimer::singleShot(hold, this, [] { QCoreApplication::quit(); });
  }
};

int main(int argc, char **argv) {
  const auto *isolated = std::getenv("MYVID_ISOLATED_TEST");
  const auto *display = std::getenv("WAYLAND_DISPLAY");
  const auto *sink = std::getenv("PULSE_SINK");
  if (argc != 3 || !isolated || std::strcmp(isolated, "1") ||
      !display || std::strcmp(display, "myvid-isolated") ||
      !sink || std::strcmp(sink, "myvid_null")) return 2;
  char *end = nullptr;
  long hold = std::strtol(argv[2], &end, 10);
  if (*end || hold < 3000 || hold > 15000) return 2;
  if (!std::strcmp(argv[1], "qt-gl")) {
    QApplication app(argc, argv);
    GlProbe probe(static_cast<int>(hold));
    probe.resize(960, 600);
    probe.show();
    QTimer::singleShot(hold + 5000, &app, [] { QCoreApplication::exit(3); });
    return app.exec();
  }
  if (std::strcmp(argv[1], "cuda-context")) return 2;
  void *driver = dlopen("libcuda.so.1", RTLD_NOW | RTLD_LOCAL);
  if (!driver) return 3;
  using Status = int;
  using Context = void *;
  const auto init = reinterpret_cast<Status (*)(unsigned)>(dlsym(driver, "cuInit"));
  const auto get = reinterpret_cast<Status (*)(int *, int)>(dlsym(driver, "cuDeviceGet"));
  const auto retain = reinterpret_cast<Status (*)(Context *, int)>(dlsym(driver, "cuDevicePrimaryCtxRetain"));
  const auto set = reinterpret_cast<Status (*)(Context)>(dlsym(driver, "cuCtxSetCurrent"));
  const auto release = reinterpret_cast<Status (*)(int)>(dlsym(driver, "cuDevicePrimaryCtxRelease_v2"));
  int device = -1;
  if (!init || !get || !retain || !set || !release || init(0) || get(&device, 0)) return 3;
  Context ctx = nullptr;
  if (retain(&ctx, device) || !ctx) return 4;
  int rc = set(ctx);
  if (!rc) {
    std::printf("READY cuda-context ordinal=%d\n", device);
    std::fflush(stdout);
    std::this_thread::sleep_for(std::chrono::milliseconds(hold));
    rc = set(nullptr);
  }
  const int released = release(device);
  dlclose(driver);
  return rc || released ? 5 : 0;
}

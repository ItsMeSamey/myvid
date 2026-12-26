// Test-only: production methods and frame declaration are extracted verbatim
// into the private build's include directory, with exact source hash checks.
// This adapter forwards to the real private GL context; only the second
// allocation receives an invalid width, yielding a genuine GL error.
#include <QGuiApplication>
#include <QOffscreenSurface>
#include <QOpenGLContext>
#include <QOpenGLExtraFunctions>
#include <QSurfaceFormat>
#include <QByteArray>
#include <QFileInfo>
#include <cassert>
#include <cstdio>
#include <cstdint>
#include <array>
#include "native_frame_info_exact.inc"

static unsigned nativeReleases=0;
static void my_video_release_textures(void* renderer) {
    assert(renderer==nullptr); // no native decoder pin claimed by this fixture
    ++nativeReleases;
}
struct ForwardGL {
    QOpenGLExtraFunctions* real;
    unsigned images=0;
    bool inject=false,sawInvalidValue=false;
    std::array<GLuint,3> generated{};
    void glGenTextures(GLsizei n,GLuint* out) {
        real->glGenTextures(n,out);
        generated={};
        for(int i=0;i<n;i++)generated[i]=out[i];
    }
    void glDeleteTextures(GLsizei n,const GLuint* names){real->glDeleteTextures(n,names);}
    GLenum glGetError(){const auto e=real->glGetError();if(e==GL_INVALID_VALUE)sawInvalidValue=true;return e;}
    void glGetIntegerv(GLenum key,GLint* value){real->glGetIntegerv(key,value);}
    void glBindBuffer(GLenum target,GLuint value){real->glBindBuffer(target,value);}
    void glBindTexture(GLenum target,GLuint value){real->glBindTexture(target,value);}
    void glTexParameteri(GLenum target,GLenum key,GLint value){real->glTexParameteri(target,key,value);}
    void glTexImage2D(GLenum target,GLint level,GLint internal,GLsizei w,GLsizei h,GLint border,GLenum format,GLenum type,const void* pixels){
        ++images;
        real->glTexImage2D(target,level,internal,inject&&images==2?-1:w,h,border,format,type,pixels);
    }
};
struct ExactPlaneOwner {
    void* renderer=nullptr;
    GLuint planes[3]{};
    NativeFrameInfo info{};
    bool profileMemory=false;
#define QOpenGLExtraFunctions ForwardGL
#include "plane_methods_exact.inc"
#undef QOpenGLExtraFunctions
};
int main(int argc,char** argv){
    assert(qEnvironmentVariable("MYVID_PRIVATE_GL_UPLOAD_TEST")=="1");
    assert(qEnvironmentVariable("LIBGL_ALWAYS_SOFTWARE")=="1");
    for(const auto* path:{"/dev/dri","/dev/nvidia0","/dev/nvidiactl","/dev/nvidia-uvm","/run/user","/home/a"})
        assert(!QFileInfo::exists(QString::fromLatin1(path)));
    QGuiApplication app(argc,argv);
    QSurfaceFormat format;format.setRenderableType(QSurfaceFormat::OpenGL);
    format.setProfile(QSurfaceFormat::CoreProfile);format.setVersion(3,3);
    QOpenGLContext ctx;ctx.setFormat(format);assert(ctx.create()&&!ctx.isOpenGLES());
    const auto actual=ctx.format();assert(actual.majorVersion()>3||(actual.majorVersion()==3&&actual.minorVersion()>=3));
    QOffscreenSurface surface;surface.setFormat(actual);surface.create();
    assert(surface.isValid()&&ctx.makeCurrent(&surface)&&QOpenGLContext::currentContext()==&ctx);
    auto* gl=ctx.extraFunctions();assert(gl);gl->initializeOpenGLFunctions();
    const auto* name=gl->glGetString(GL_RENDERER);
    assert(name&&QByteArray(reinterpret_cast<const char*>(name)).toLower().contains("llvmpipe"));
    GLuint sentinel=0,pbo=0;gl->glGenTextures(1,&sentinel);gl->glBindTexture(GL_TEXTURE_2D,sentinel);
    gl->glGenBuffers(1,&pbo);gl->glBindBuffer(GL_PIXEL_UNPACK_BUFFER,pbo);
    assert(sentinel&&pbo&&gl->glGetError()==GL_NO_ERROR);
    auto check=[&]{
        GLint t=0,b=0;gl->glGetIntegerv(GL_TEXTURE_BINDING_2D,&t);gl->glGetIntegerv(GL_PIXEL_UNPACK_BUFFER_BINDING,&b);
        assert(GLuint(t)==sentinel&&GLuint(b)==pbo&&gl->glGetError()==GL_NO_ERROR);
    };
    ForwardGL api{gl};
    ExactPlaneOwner owner;
    NativeFrameInfo next{};next.width=16;next.height=16;next.layout=2;next.epoch=9;
    api.inject=true;
    assert(!owner.preparePlanes(&api,next));
    assert(api.images==2&&api.sawInvalidValue&&nativeReleases==1);
    assert(!owner.planes[0]&&!owner.planes[1]&&!owner.planes[2]);
    for(const auto id:api.generated){assert(id&&!gl->glIsTexture(id));}
    check();
    // Same representation and epoch as the failed attempt. Names were not
    // published, so the retry must actually create all three new planes.
    owner.info=next;api.inject=false;api.images=0;
    assert(owner.preparePlanes(&api,next)&&api.images==3&&nativeReleases==2);
    for(unsigned i=0;i<3;i++)assert(owner.planes[i]&&gl->glIsTexture(owner.planes[i]));
    check();
    api.images=0;
    assert(owner.preparePlanes(&api,next)&&api.images==0&&nativeReleases==2);
    // A different raster retires the old allocation before attempting
    // replacement. A second controlled error cannot leave either set live.
    const std::array<GLuint,3> old{owner.planes[0],owner.planes[1],owner.planes[2]};
    next.width=32;api.inject=true;api.images=0;
    assert(!owner.preparePlanes(&api,next)&&api.images==2&&nativeReleases==3);
    assert(!owner.planes[0]&&!owner.planes[1]&&!owner.planes[2]);
    for(const auto id:old)assert(!gl->glIsTexture(id));
    for(const auto id:api.generated)assert(id&&!gl->glIsTexture(id));
    check();
    gl->glBindTexture(GL_TEXTURE_2D,0);gl->glBindBuffer(GL_PIXEL_UNPACK_BUFFER,0);
    gl->glDeleteTextures(1,&sentinel);gl->glDeleteBuffers(1,&pbo);
    assert(gl->glGetError()==GL_NO_ERROR);
    ctx.doneCurrent();
    std::puts("QT_PLANE_TRANSACTION_REAL_GL_INVALID_WIDTH_PASS");
}

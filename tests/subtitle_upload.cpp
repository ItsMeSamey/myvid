// Isolated source-only fixture. Run only with a private software EGL
// context and no user media. Real GL errors are injected by forwarding an
// invalid enum/value at the exact operation; no fabricated acceptance.
#define GL_GLEXT_PROTOTYPES 1
#include <EGL/egl.h>
#include <EGL/eglext.h>
// The production helper's Qt qopengl.h owns all GL declarations,
// including Qt's extension prototypes selected above. Mixing system
// glext.h and Qt qopenglext.h redefines GL_GLEXT_VERSION.
#include "../ui/subtitle_upload.hpp"
#include <array>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <limits>
#include <stdexcept>
#include <utility>
#define CHECK(x) do{if(!(x))throw std::runtime_error(#x);}while(false)
using subtitle_upload::Admission;using subtitle_upload::Result;
struct Gl{
    bool failImage=false,failSub=false,failRestore=false,uploadSeen=false;
    GLuint generated=0;
    GLenum glGetError(){return ::glGetError();}
    void glGetIntegerv(GLenum n,GLint* v){::glGetIntegerv(n,v);}
    void glGenTextures(GLsizei n,GLuint* p){::glGenTextures(n,p);generated=*p;}
    void glDeleteTextures(GLsizei n,const GLuint* p){::glDeleteTextures(n,p);}
    void glBindTexture(GLenum t,GLuint id){::glBindTexture(t,id);}
    void glTexParameteri(GLenum t,GLenum p,GLint v){::glTexParameteri(t,p,v);}
    void glBindBuffer(GLenum t,GLuint id){::glBindBuffer(t,id);}
    void glPixelStorei(GLenum p,GLint v){
        ::glPixelStorei(p,v);
        if(failRestore&&uploadSeen&&p==GL_UNPACK_ALIGNMENT){
            failRestore=false;
            // Invalid alignment produces an actual GL error without
            // changing the already restored original legal value.
            ::glPixelStorei(GL_UNPACK_ALIGNMENT,3);
        }
    }
    void glTexImage2D(GLenum t,GLint l,GLint in,GLsizei w,GLsizei h,GLint b,GLenum f,GLenum ty,const void* p){
        ::glTexImage2D(t,l,failImage?GLint(0xdead):in,w,h,b,f,ty,p);failImage=false;uploadSeen=true;
    }
    void glTexSubImage2D(GLenum t,GLint l,GLint x,GLint y,GLsizei w,GLsizei h,GLenum f,GLenum ty,const void* p){
        ::glTexSubImage2D(t,l,x,y,w,h,failSub?GLenum(0xdead):f,ty,p);failSub=false;uploadSeen=true;
    }
    void next(){uploadSeen=false;generated=0;}
};
struct State{
    GLuint bound=0,pbo=0;GLint row=3,align=8,skipRows=1,skipPixels=1;
    State(){
        ::glGenTextures(1,&bound);::glActiveTexture(GL_TEXTURE5);::glBindTexture(GL_TEXTURE_2D,bound);
        ::glGenBuffers(1,&pbo);::glBindBuffer(GL_PIXEL_UNPACK_BUFFER,pbo);
        ::glBufferData(GL_PIXEL_UNPACK_BUFFER,64,nullptr,GL_STREAM_DRAW);
        ::glPixelStorei(GL_UNPACK_ROW_LENGTH,row);::glPixelStorei(GL_UNPACK_ALIGNMENT,align);
        ::glPixelStorei(GL_UNPACK_SKIP_ROWS,skipRows);::glPixelStorei(GL_UNPACK_SKIP_PIXELS,skipPixels);
        check();
    }
    void check()const{
        for(auto [p,want]:std::array<std::pair<GLenum,GLint>,7>{{
          {GL_ACTIVE_TEXTURE,GL_TEXTURE5},{GL_TEXTURE_BINDING_2D,GLint(bound)},
          {GL_PIXEL_UNPACK_BUFFER_BINDING,GLint(pbo)},{GL_UNPACK_ROW_LENGTH,row},
          {GL_UNPACK_ALIGNMENT,align},{GL_UNPACK_SKIP_ROWS,skipRows},{GL_UNPACK_SKIP_PIXELS,skipPixels}}}){
            GLint got=0;::glGetIntegerv(p,&got);CHECK(got==want);
        }
        CHECK(::glGetError()==GL_NO_ERROR);
    }
    ~State(){::glDeleteTextures(1,&bound);::glDeleteBuffers(1,&pbo);}
};
static void pure(){
    Admission a;unsigned char pixel=7;
    CHECK(!a.admits(0,0)&&!a.seen());
    CHECK(a.admits(1,10));a.fail(10);
    for(int i=0;i<64;++i)CHECK(!a.admits(1,10)); // paused unchanged paints
    CHECK(a.admits(1,11));a.fail(11);
    CHECK(!a.admits(1,12)&&!a.admits(1,100));
    CHECK(a.admits(2,100));a.finish();CHECK(!a.admits(2,101));
    a.reset();CHECK(a.admits(2,101)); // genuine exposure/renderer retirement
    CHECK(!subtitle_upload::validCue(5,&pixel,0,1,0,0,1,1));
    CHECK(!subtitle_upload::validCue(5,&pixel,8192,8192,0,0,1,1));
    CHECK(!subtitle_upload::validCue(5,&pixel,1,1,std::numeric_limits<float>::quiet_NaN(),0,1,1));
    CHECK(subtitle_upload::validCue(5,&pixel,1,1,0,0,1,1));
    std::puts("SUBTITLE_RECEIPT_GATE_PASS");
}
static void run(){
    State state;Gl gl;Admission a;GLuint texture=0;unsigned w=0,h=0;
    std::array<unsigned char,16> red{{250,7,9,255,250,7,9,255,250,7,9,255,250,7,9,255}};
    std::array<unsigned char,16> blue{{5,11,245,255,5,11,245,255,5,11,245,255,5,11,245,255}};
    auto tryUpload=[&](std::uint64_t id,std::uint64_t upload,const auto& bytes,unsigned x=2,unsigned y=2){
        CHECK(a.admits(id,upload));gl.next();
        auto result=subtitle_upload::upload(&gl,texture,w,h,x,y,bytes.data());
        if(result==Result::Failed)a.fail(upload);else a.finish();
        state.check();return result;
    };
    auto pixels=[&](const auto& want){
        CHECK(texture&&w==2&&h==2&&::glIsTexture(texture));
        std::array<unsigned char,16> data{};::glBindTexture(GL_TEXTURE_2D,texture);
        ::glGetTexImage(GL_TEXTURE_2D,0,GL_RGBA,GL_UNSIGNED_BYTE,data.data());
        ::glBindTexture(GL_TEXTURE_2D,state.bound);CHECK(data==want);state.check();
    };
    gl.failImage=true;CHECK(tryUpload(1,10,red)==Result::Failed);
    CHECK(!texture&&!w&&!h&&gl.generated&&!::glIsTexture(gl.generated));
    for(int i=0;i<64;++i)CHECK(!a.admits(1,10));
    CHECK(tryUpload(1,11,red)==Result::Committed);pixels(red);
    const GLuint valid=texture;
    CHECK(tryUpload(2,11,blue)==Result::Committed&&texture==valid);pixels(blue);
    gl.failSub=true;CHECK(tryUpload(3,11,red)==Result::Failed);
    CHECK(!texture&&!w&&!h&&!::glIsTexture(valid));
    CHECK(!a.admits(3,11));gl.failRestore=true;
    CHECK(tryUpload(3,12,red)==Result::Failed&&!texture&&!w&&!h&&!::glIsTexture(gl.generated));
    CHECK(!a.admits(3,13)&&!a.admits(3,100));
    // Same exact valid paused cue (no newer video upload) following a
    // genuine hidden/renderer retirement gets a fresh opportunity. It
    // never changes immutable native id/metadata to obtain that recovery.
    a.reset();CHECK(tryUpload(3,12,red)==Result::Committed);pixels(red);
    // Nonzero invalid metadata and unsupported extents are terminal. The
    // previous valid small allocation remains reusable, not displayed as
    // the new cue; no new texture storage or per-paint upload attempt.
    const GLuint reusable=texture;
    CHECK(a.admits(4,12));
    CHECK(!subtitle_upload::validCue(4,red.data(),0,2,0,0,1,1));a.finish();
    CHECK(!a.admits(4,13)&&texture==reusable);pixels(red);
    CHECK(tryUpload(5,13,blue,0,2)==Result::Unsupported);
    CHECK(!a.admits(5,14)&&texture==reusable);pixels(red);
    ::glDeleteTextures(1,&texture);
    std::puts("SUBTITLE_GL_ALLOCATION_SUBIMAGE_RESTORE_PASS");
}
int main(){
    try{
        CHECK(std::getenv("MYVID_PRIVATE_SUBTITLE_GL_TEST")&&std::strcmp(std::getenv("MYVID_PRIVATE_SUBTITLE_GL_TEST"),"1")==0);
        pure();
        auto display=eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA,EGL_DEFAULT_DISPLAY,nullptr);CHECK(display!=EGL_NO_DISPLAY);
        EGLint major=0,minor=0;CHECK(eglInitialize(display,&major,&minor));CHECK(eglBindAPI(EGL_OPENGL_API));
        const EGLint attrs[]={EGL_SURFACE_TYPE,EGL_PBUFFER_BIT,EGL_RENDERABLE_TYPE,EGL_OPENGL_BIT,EGL_RED_SIZE,8,EGL_GREEN_SIZE,8,EGL_BLUE_SIZE,8,EGL_NONE};
        EGLConfig cfg;EGLint count=0;CHECK(eglChooseConfig(display,attrs,&cfg,1,&count)&&count==1);
        const EGLint pb[]={EGL_WIDTH,1,EGL_HEIGHT,1,EGL_NONE};auto surface=eglCreatePbufferSurface(display,cfg,pb);CHECK(surface!=EGL_NO_SURFACE);
        const EGLint ctx[]={EGL_CONTEXT_MAJOR_VERSION,3,EGL_CONTEXT_MINOR_VERSION,3,EGL_CONTEXT_OPENGL_PROFILE_MASK,EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT,EGL_NONE};
        auto context=eglCreateContext(display,cfg,EGL_NO_CONTEXT,ctx);CHECK(context!=EGL_NO_CONTEXT&&eglMakeCurrent(display,surface,surface,context));
        auto renderer=reinterpret_cast<const char*>(::glGetString(GL_RENDERER));CHECK(renderer&&std::strstr(renderer,"llvmpipe"));
        run();eglMakeCurrent(display,EGL_NO_SURFACE,EGL_NO_SURFACE,EGL_NO_CONTEXT);eglDestroyContext(display,context);eglDestroySurface(display,surface);eglTerminate(display);
        return 0;
    }catch(const std::exception& e){std::fprintf(stderr,"FAIL %s\n",e.what());return 1;}
}

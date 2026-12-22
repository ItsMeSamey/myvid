#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GL/gl.h>
#include <cstdio>
#include <vector>
#include <cassert>
#include <algorithm>
#include <cmath>
#include <cstdlib>
#include <cstdint>
extern "C" {
struct NativeFrameInfo { unsigned width,height,ten_bit; double pts; void* context; };
void* my_native_open(const char*);
int my_native_next(void*,NativeFrameInfo*);
int my_native_upload(void*,unsigned,unsigned);
int my_native_seek(void*,double);
void my_native_close(void*);
}
int main(int argc,char** argv){
 assert(argc==3);
 int depth=std::atoi(argv[2]); assert(depth==8||depth==10);
 auto query=(PFNEGLQUERYDEVICESEXTPROC)eglGetProcAddress("eglQueryDevicesEXT");
 auto display=(PFNEGLGETPLATFORMDISPLAYEXTPROC)eglGetProcAddress("eglGetPlatformDisplayEXT");
 EGLDeviceEXT devices[16];EGLint count=0;assert(query(16,devices,&count));
 EGLDisplay d=EGL_NO_DISPLAY;EGLContext c=EGL_NO_CONTEXT;
 for(int i=0;i<count;i++){d=display(EGL_PLATFORM_DEVICE_EXT,devices[i],nullptr);if(!eglInitialize(d,nullptr,nullptr))continue;eglBindAPI(EGL_OPENGL_API);EGLConfig cfg;EGLint n;EGLint attrs[]={EGL_RENDERABLE_TYPE,EGL_OPENGL_BIT,EGL_SURFACE_TYPE,EGL_PBUFFER_BIT,EGL_NONE};eglChooseConfig(d,attrs,&cfg,1,&n);c=eglCreateContext(d,cfg,EGL_NO_CONTEXT,nullptr);if(c!=EGL_NO_CONTEXT&&eglMakeCurrent(d,EGL_NO_SURFACE,EGL_NO_SURFACE,c))break;eglTerminate(d);c=EGL_NO_CONTEXT;}
 assert(c!=EGL_NO_CONTEXT);
 void* v=my_native_open(argv[1]);assert(v);
 NativeFrameInfo f{};assert(my_native_next(v,&f)==1);assert(f.ten_bit==unsigned(depth==10));
 GLuint tex[2];glGenTextures(2,tex);
 for(int i=0;i<2;i++){glBindTexture(GL_TEXTURE_2D,tex[i]);glTexImage2D(GL_TEXTURE_2D,0,i?(f.ten_bit?GL_RG16:GL_RG8):(f.ten_bit?GL_R16:GL_R8),i?(f.width+1)/2:f.width,i?(f.height+1)/2:f.height,0,i?GL_RG:GL_RED,f.ten_bit?GL_UNSIGNED_SHORT:GL_UNSIGNED_BYTE,nullptr);}
 auto read=[&](int plane){
  unsigned size=plane?2*((f.width+1)/2)*((f.height+1)/2):f.width*f.height;
  std::vector<std::uint16_t> pixels(size);
  glBindTexture(GL_TEXTURE_2D,tex[plane]);glPixelStorei(GL_PACK_ALIGNMENT,1);
  glGetTexImage(GL_TEXTURE_2D,0,plane?GL_RG:GL_RED,GL_UNSIGNED_SHORT,pixels.data());
  assert(glGetError()==GL_NO_ERROR);return pixels;
 };
 assert(std::abs(f.pts)<0.001);assert(my_native_upload(v,tex[0],tex[1])==0);
 const auto y0=read(0);const auto uv0=read(1);
 for(const auto* p:{&y0,&uv0}){
  const auto [low,high]=std::minmax_element(p->begin(),p->end());
  assert(*low<16000 && *high>26000);
  if(depth==10) assert(std::any_of(p->begin(),p->end(),[](auto n){return n%257!=0;}));
 }
 int frames=1,status=0;double last=f.pts;
 while((status=my_native_next(v,&f))==1){
  assert(f.pts>last);last=f.pts;
  assert(f.ten_bit==unsigned(depth==10));assert(my_native_upload(v,tex[0],tex[1])==0);frames++;
 }
 assert(status==0&&frames==60&&last>1.9);
 assert(my_native_seek(v,1.0)==0);
 do{assert(my_native_next(v,&f)==1);}while(f.pts<0.999);
 assert(f.pts<1.05);assert(my_native_upload(v,tex[0],tex[1])==0);
 assert(read(0)!=y0);
 assert(my_native_seek(v,0)==0);assert(my_native_next(v,&f)==1);
 assert(std::abs(f.pts)<0.001);assert(my_native_upload(v,tex[0],tex[1])==0);
 assert(read(0)==y0&&read(1)==uv0);
 my_native_close(v);glDeleteTextures(2,tex);eglMakeCurrent(d,EGL_NO_SURFACE,EGL_NO_SURFACE,EGL_NO_CONTEXT);eglDestroyContext(d,c);eglTerminate(d);
 printf("Native C ABI: %d %d-bit frames, Y/UV pixels and two seeks verified\n",frames,depth);
}

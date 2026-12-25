#include <QGuiApplication>
#include <QOffscreenSurface>
#include <QOpenGLContext>
#include <QOpenGLExtraFunctions>
#include <QOpenGLFramebufferObject>
#include <QOpenGLShaderProgram>
#include <QOpenGLVertexArrayObject>
#include <QFile>
#include <QVector2D>
#include <QVector3D>
#include <QMatrix3x3>
#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <vector>

static QByteArray read(const char* path){QFile f(QString::fromUtf8(path));return f.open(QIODevice::ReadOnly)?f.readAll():QByteArray{};}
static const char* reference=R"GLSL(#version 330 core
uniform sampler2D planeY,planeUV,planeV,backdrop;
uniform int pixelLayout,historyPass,flipVideo,prefilterEnabled;
uniform ivec2 framePixels,prefilterPixels;
uniform vec2 backdropTexel;
uniform float historyAlpha;
uniform mat3 yuvMatrix;
uniform vec3 yuvOffset,yuvScale;
in vec2 uv;
out vec4 color;
vec3 sourceVideo(vec2 p){
 if(flipVideo!=0)p.y=1.0-p.y;
 vec2 chroma=pixelLayout==1?texture(planeUV,p).rg:vec2(texture(planeUV,p).r,texture(planeV,p).r);
 return yuvMatrix*((vec3(texture(planeY,p).r,chroma)-yuvOffset)*yuvScale);
}
void main(){
 if(historyPass==3){
  ivec2 cell=ivec2(gl_FragCoord.xy),lo=cell*framePixels/prefilterPixels,hi=(cell+ivec2(1))*framePixels/prefilterPixels,span=hi-lo;
  vec3 acc=vec3(0);
#ifdef MYVID_AREA_LEGACY_BENCH
  // Historical midpoint implementation, benchmark reference only.
  for(int y=0;y<span.y;y+=2)for(int x=0;x<span.x;x+=2){
   ivec2 pairSize=min(ivec2(2),span-ivec2(x,y));
   vec2 at=(vec2(lo+ivec2(x,y))+.5*vec2(pairSize))/vec2(framePixels);
   acc+=sourceVideo(at)*float(pairSize.x*pairSize.y);
  }
#else
  // Independent oracle: reconstruct every luma-center chroma sample.
  // A subsampled chroma knot can fall inside a 2x2 luma midpoint.
  for(int y=0;y<span.y;++y)for(int x=0;x<span.x;++x){
   vec2 at=(vec2(lo+ivec2(x,y))+.5)/vec2(framePixels);
   acc+=sourceVideo(at);
  }
#endif
  ivec2 maxBin=(framePixels+prefilterPixels-ivec2(1))/prefilterPixels;
  float norm=float(maxBin.x*maxBin.y);
  color=vec4(acc/norm,float(span.x*span.y)/norm);
 }else if(prefilterEnabled!=0){
  vec4 sum=vec4(0);vec2 base=6.0*floor(gl_FragCoord.xy);
  for(int y=0;y<3;y++)for(int x=0;x<3;x++)sum+=texture(backdrop,(base+vec2(2*x+1,2*y+1))/vec2(prefilterPixels));
  color=vec4(sum.rgb/max(sum.a,0.00001),historyAlpha);
 }else{
  vec3 sum=vec3(0);
  for(int y=0;y<6;y++)for(int x=0;x<6;x++){
   vec2 at=clamp(uv+(vec2(x,y)+.5-3.0)*backdropTexel/6.0,vec2(0),vec2(1));
   sum+=sourceVideo(at);
  }
  color=vec4(sum/36.0,historyAlpha);
 }
})GLSL";
int main(int argc,char**argv){
 if(argc!=3&&argc!=4)return 2;
 QGuiApplication app(argc,argv);QSurfaceFormat fmt;fmt.setRenderableType(QSurfaceFormat::OpenGL);fmt.setProfile(QSurfaceFormat::CoreProfile);fmt.setVersion(3,3);
 QOpenGLContext ctx;ctx.setFormat(fmt);if(!ctx.create())return 3;
 QOffscreenSurface surface;surface.setFormat(ctx.format());surface.create();if(!surface.isValid()||!ctx.makeCurrent(&surface))return 4;
 auto gl=ctx.extraFunctions();const char*gpu=reinterpret_cast<const char*>(gl->glGetString(GL_RENDERER));if(!gpu)return 5;
 const bool bench=qEnvironmentVariableIsSet("MYVID_AREA_GPU");
 if(bench?(!std::strstr(gpu,"NVIDIA")):(!std::strstr(gpu,"llvmpipe"))){fprintf(stderr,"Unexpected renderer %s\n",gpu);return 5;}
 if(argc==4&&!bench)return 2;
 QOpenGLShaderProgram before,after,benchmarkBefore;
 auto link=[&](QOpenGLShaderProgram&s,QByteArray frag){return s.addShaderFromSourceCode(QOpenGLShader::Vertex,read(argv[1]))&&s.addShaderFromSourceCode(QOpenGLShader::Fragment,frag)&&s.link();};
 // The optional historical shader is a timing baseline, never the parity oracle.
 if(!link(before,QByteArray(reference))||!link(after,read(argv[2]))){fprintf(stderr,"%s %s\n",qPrintable(before.log()),qPrintable(after.log()));return 6;}
 if(bench){
  QByteArray legacy(reference);legacy.insert(legacy.indexOf('\n')+1,"#define MYVID_AREA_LEGACY_BENCH 1\n");
  if(!link(benchmarkBefore,argc==4?read(argv[3]):legacy)){fprintf(stderr,"%s\n",qPrintable(benchmarkBefore.log()));return 6;}
 }
 QOpenGLVertexArrayObject vao;vao.create();vao.bind();GLuint tex[3];gl->glGenTextures(3,tex);gl->glPixelStorei(GL_UNPACK_ALIGNMENT,1);
 while(gl->glGetError()!=GL_NO_ERROR){}
 auto upload=[&](int index,int w,int h,int channels,int bits,int seed){
  gl->glActiveTexture(GL_TEXTURE0+index);gl->glBindTexture(GL_TEXTURE_2D,tex[index]);
  gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);
  gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);
  if(bits==8){std::vector<unsigned char> pixels(size_t(w)*h*channels);for(size_t i=0;i<pixels.size();++i)pixels[i]=(i*73+(i/7)*31+seed*59)&255;
   gl->glTexImage2D(GL_TEXTURE_2D,0,channels==1?GL_R8:GL_RG8,w,h,0,channels==1?GL_RED:GL_RG,GL_UNSIGNED_BYTE,pixels.data());
  }else{std::vector<unsigned short> pixels(size_t(w)*h*channels);for(size_t i=0;i<pixels.size();++i)pixels[i]=((i*73+(i/7)*31+seed*59)&1023)<<6;
   gl->glTexImage2D(GL_TEXTURE_2D,0,channels==1?GL_R16:GL_RG16,w,h,0,channels==1?GL_RED:GL_RG,GL_UNSIGNED_SHORT,pixels.data());}
  if(auto err=gl->glGetError();err!=GL_NO_ERROR){fprintf(stderr,"texture upload GL error %x, %d-bit %d channels\n",err,bits,channels);std::exit(10);}
 };
 auto setup=[&](QOpenGLShaderProgram&s,int bits,int layout,bool full,int flip,int pass,QSize src,QSize dst){
  for(int i=0;i<3;++i){gl->glActiveTexture(GL_TEXTURE0+i);gl->glBindTexture(GL_TEXTURE_2D,tex[i]);}
  s.bind();s.setUniformValue("planeY",0);s.setUniformValue("planeUV",1);s.setUniformValue("planeV",2);s.setUniformValue("stackUi",5);s.setUniformValue("stackResult",6);s.setUniformValue("backdrop",3);s.setUniformValue("bitmapSubtitle",4);
  s.setUniformValue("pixelLayout",layout);s.setUniformValue("sourceTenBit",bits==10?1:0);s.setUniformValue("historyPass",pass);s.setUniformValue("flipVideo",flip);s.setUniformValue("prefilterEnabled",0);
  gl->glUniform2i(s.uniformLocation("framePixels"),src.width(),src.height());gl->glUniform2i(s.uniformLocation("prefilterPixels"),dst.width(),dst.height());
  s.setUniformValue("backdropTexel",QVector2D(1.f/dst.width(),1.f/dst.height()));s.setUniformValue("historyAlpha",1.f);
  const float norm=bits==8?255.f:65535.f/64.f;
  const float shift=bits==8?1.f:4.f;
  const float matrix[]={1.f,0.f,1.5748f,1.f,-.187324f,-.468124f,1.f,1.8556f,0.f};
  s.setUniformValue("yuvMatrix",QMatrix3x3(matrix));
  s.setUniformValue("yuvOffset",QVector3D(full?0.f:16.f*shift/norm,128.f*shift/norm,128.f*shift/norm));
  s.setUniformValue("yuvScale",QVector3D(full?norm/(bits==8?255.f:1023.f):norm/(219.f*shift),full?norm/(bits==8?255.f:1023.f):norm/(224.f*shift),full?norm/(bits==8?255.f:1023.f):norm/(224.f*shift)));
 };
 auto draw=[&](QOpenGLShaderProgram&s,int bits,int layout,bool full,int flip,int pass,QSize src,QSize dst,QOpenGLFramebufferObject&f){
  f.bind();gl->glViewport(0,0,dst.width(),dst.height());gl->glDisable(GL_BLEND);vao.bind();
  auto check=[&](const char* stage){if(auto err=gl->glGetError();err!=GL_NO_ERROR){fprintf(stderr,"%s %s GL error %x pass %d bits %d layout %d ES=%d\n",&s==&before?"reference":"candidate",stage,err,pass,bits,layout,ctx.isOpenGLES());std::exit(11);}};
  check("bind");setup(s,bits,layout,full,flip,pass,src,dst);check("uniforms");gl->glDrawArrays(GL_TRIANGLES,0,3);check("draw");s.release();
  std::vector<float> pixels(size_t(dst.width())*dst.height()*4);gl->glReadPixels(0,0,dst.width(),dst.height(),GL_RGBA,GL_FLOAT,pixels.data());
  check("read");return pixels;
 };
 QOpenGLFramebufferObjectFormat ff;ff.setInternalTextureFormat(GL_RGBA16F);
 auto pipeline=[&](QOpenGLShaderProgram&s,int bits,int layout,bool full,int flip,QSize src,QSize raw,QOpenGLFramebufferObject&pre,QOpenGLFramebufferObject&out){
   QSize area=raw*6;
   pre.bind();gl->glViewport(0,0,area.width(),area.height());vao.bind();setup(s,bits,layout,full,flip,3,src,area);gl->glDrawArrays(GL_TRIANGLES,0,3);s.release();
   out.bind();gl->glViewport(0,0,raw.width(),raw.height());setup(s,bits,layout,full,flip,1,src,raw);
   gl->glActiveTexture(GL_TEXTURE3);gl->glBindTexture(GL_TEXTURE_2D,pre.texture());gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);
   s.setUniformValue("prefilterEnabled",1);gl->glUniform2i(s.uniformLocation("prefilterPixels"),area.width(),area.height());gl->glDrawArrays(GL_TRIANGLES,0,3);s.release();
 };
 auto pipelineRead=[&](QOpenGLShaderProgram&s,int bits,int layout,bool full,int flip,QSize src,QSize raw){
   QOpenGLFramebufferObject pre(raw*6,ff),out(raw,ff);if(!pre.isValid()||!out.isValid())std::exit(12);
   pipeline(s,bits,layout,full,flip,src,raw,pre,out);
   std::vector<float> pixels(size_t(raw.width())*raw.height()*4);gl->glReadPixels(0,0,raw.width(),raw.height(),GL_RGBA,GL_FLOAT,pixels.data());
   if(gl->glGetError()!=GL_NO_ERROR)std::exit(13);return pixels;
 };
 double worst=0;uint64_t channels=0;float lo=100,hi=-100;bool diagnosticBinChecked=false;
 fprintf(stderr,"YUV area gather extensions: texture_gather=%d gpu_shader5=%d\n",
         int(ctx.hasExtension(QByteArrayLiteral("GL_ARB_texture_gather"))),
         int(ctx.hasExtension(QByteArrayLiteral("GL_ARB_gpu_shader5"))));
 for(QSize src:{QSize(383,217),QSize(73,1),QSize(1,59)})for(int bits:{8,10})for(int layout:{1,2}){
  upload(0,src.width(),src.height(),1,bits,1);upload(1,(src.width()+1)/2,(src.height()+1)/2,layout==1?2:1,bits,2);upload(2,(src.width()+1)/2,(src.height()+1)/2,1,bits,3);
  for(bool full:{false,true})for(int flip:{0,1})for(int pass:{1,3}){
   QSize dst(std::max(1,(src.width()+47)/48),std::max(1,(src.height()+47)/48));
   QOpenGLFramebufferObject f(dst,ff);if(!f.isValid())return 7;
   auto a=pass==3?pipelineRead(before,bits,layout,full,flip,src,dst):draw(before,bits,layout,full,flip,pass,src,dst,f);
   auto b=pass==3?pipelineRead(after,bits,layout,full,flip,src,dst):draw(after,bits,layout,full,flip,pass,src,dst,f);
   if(a.empty()||a.size()!=b.size())return 8;
   if(src==QSize(383,217)&&bits==8&&layout==2&&!full&&flip==0&&pass==3){
    // Exact worst diagnostic case from Vid66: blue at raw bin(2,0),
    // source [95,143)x[0,43). Independent CPU ideal reconstructed
    // each uploaded normalized luma/chroma center and affine matrix.
    constexpr size_t index=4*2+2;
    constexpr double oldCandidate=.505859375,recordedIdeal=.511768754;
    constexpr int sw=383,sh=217,cw=(sw+1)/2,ch=(sh+1)/2;
    auto code=[](int x,int y,int w,int seed){
     uint64_t i=uint64_t(y)*w+x;return double((i*73+(i/7)*31+seed*59)&255);
    };
    double ySum=0.,uSum=0.;int count=0;
    for(int y=0;y<43;++y)for(int x=95;x<143;++x){
     ySum+=code(x,y,sw,1);
     const double cx=std::clamp((x+.5)*cw/sw-.5,0.,double(cw-1));
     const double cy=std::clamp((y+.5)*ch/sh-.5,0.,double(ch-1));
     const int xx=int(cx),yy=int(cy),x1=std::min(xx+1,cw-1),y1=std::min(yy+1,ch-1);
     const double fx=cx-xx,fy=cy-yy;
     uSum+=(1.-fy)*((1.-fx)*code(xx,yy,cw,2)+fx*code(x1,yy,cw,2))
           +fy*((1.-fx)*code(xx,y1,cw,2)+fx*code(x1,y1,cw,2));
     ++count;
    }
    const double ideal=(ySum/count-16.)/219.+1.8556*(uSum/count-128.)/224.;
    if(!std::isfinite(ideal)||std::abs(ideal-recordedIdeal)>1e-8)return 8;
    if(a.size()<=index||!std::isfinite(a[index])||!std::isfinite(b[index]))return 8;
    const double refError=std::abs(a[index]-ideal),candidateError=std::abs(b[index]-ideal);
    fprintf(stderr,"YUV area exact8 regression: old=%.9f ref=%.9f candidate=%.9f ideal=%.9f oldError=%.9f candidateError=%.9f\n",
            oldCandidate,double(a[index]),double(b[index]),ideal,std::abs(oldCandidate-ideal),candidateError);
    if(refError>.004||candidateError>.004)return 9;
    diagnosticBinChecked=true;
   }
   for(size_t i=0;i<a.size();++i){
    const double error=std::abs(double(a[i])-double(b[i]));
    if(!std::isfinite(a[i])||!std::isfinite(b[i])||!std::isfinite(error))return 8;
    worst=std::max(worst,error);if(i%4!=3){lo=std::min(lo,b[i]);hi=std::max(hi,b[i]);}channels++;
   }
  }
 }
 fprintf(stderr,"YUV area affine parity: %llu channels max %.7f output range %.3f..%.3f renderer %s\n",(unsigned long long)channels,worst,lo,hi,gpu);
 if(!diagnosticBinChecked||!channels||!std::isfinite(worst)||worst>.004||hi-lo<.25f)return 9;
 if(bench){
  const QSize src(1920,1080),dst(40,23);upload(0,src.width(),src.height(),1,10,1);upload(1,960,540,2,10,2);
  QOpenGLFramebufferObject pre(dst*6,ff),f(dst,ff);
  auto sample=[&](QOpenGLShaderProgram&s){GLuint q;gl->glGenQueries(1,&q);gl->glBeginQuery(GL_TIME_ELAPSED,q);for(int i=0;i<32;i++)pipeline(s,10,1,false,0,src,dst,pre,f);gl->glEndQuery(GL_TIME_ELAPSED);GLuint ns=0;gl->glGetQueryObjectuiv(q,GL_QUERY_RESULT,&ns);gl->glDeleteQueries(1,&q);return ns/32.;};
  sample(benchmarkBefore);sample(after);std::vector<double>a,b;for(int i=0;i<9;i++){if(i%2){b.push_back(sample(after));a.push_back(sample(benchmarkBefore));}else{a.push_back(sample(benchmarkBefore));b.push_back(sample(after));}}
  std::sort(a.begin(),a.end());std::sort(b.begin(),b.end());fprintf(stderr,"NVIDIA 1080p10 two-stage area median: reference %.0f ns affine %.0f ns ratio %.3f\n",a[4],b[4],b[4]/a[4]);
 }
 vao.release();return 0;
}

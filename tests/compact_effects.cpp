// Focused exact compact shader + geometry fixture, synthetic pixels only.
#include "../ui/compact_effects.hpp"
#include "../ui/video_program.hpp"
#include "../ui/effect_retry.hpp"
#include "../ui/presentation_receipt.hpp"
#include <QGuiApplication>
#include <QOffscreenSurface>
#include <QOpenGLContext>
#include <QOpenGLExtraFunctions>
#include <QOpenGLFramebufferObject>
#include <QOpenGLShaderProgram>
#include <QOpenGLVertexArrayObject>
#include <QFile>
#include <QElapsedTimer>
#include <QImage>
#include <QVector2D>
#include <QVector3D>
#include <QVector4D>
#include <QMatrix3x3>
#include <cstdio>
#include <cstring>
#include <vector>
#include <array>
#include <algorithm>
#include <cmath>
#include <memory>

int main(int argc,char** argv){
 QGuiApplication app(argc,argv);
 using namespace compact_effects;
 if(grid({3840,2160},{3840,2160})!=QSize(80,45)||grid({2160,3840},{2160,3840})!=QSize(45,80)||
    nominalBytes({80,45})!=72000||nominalBytes(grid({1920,1080},{3840,2160}))!=18400||
    nominalBytes(grid({7680,4320},{7680,4320}))>72000||grid({1,1},{1,1})!=QSize(1,1))return 1;
 const QRectF fit(0,0,3840,2160);
 const QSize g(80,45);QRegion r(covered(QRectF(80,80,100,100),fit,g,6));r+=covered(QRectF(3540,1800,100,100),fit,g,6);
 quint64 touched=0;for(auto q:r)touched+=quint64(q.width())*q.height();
 if(r.isEmpty()||touched>=quint64(r.boundingRect().width())*r.boundingRect().height()||nominalBytes(r.boundingRect().size())>72000)return 2;
 const auto bottom=covered(QRectF(0,2040,3840,120),fit,g,6);
 if(bottom.width()!=80||bottom.height()>=45||nominalBytes(bottom.size())>=72000)return 3;
 fprintf(stderr,"COMPACT_GEOMETRY budget4K=72000 bottom=%llu disjointCells=%llu exact\n",static_cast<unsigned long long>(nominalBytes(bottom.size())),static_cast<unsigned long long>(touched));
 GeometryCache cache;
 GeometryInput input{{3840,2160},{3840,2160},fit,{3840,2160},{},{},{},120,false};
 input.popups[0]={80,80,100,100};input.tooltip={3540,1800,100,100};
 const auto retained=cache.resolve(input);
 const auto expected=r.united(bottom);
 if(retained.coverage!=expected||retained.crop!=expected.boundingRect())return 201;
 // Keep the original alive. Identical paints must share its Qt region.
 for(int i=0;i<256;++i)if(cache.resolve(input).coverage.begin()!=retained.coverage.begin())return 202;
 auto fresh=[&](GeometryInput changed){
  const auto actual=cache.resolve(changed),reference=GeometryCache{}.resolve(changed);
  return actual.grid==reference.grid&&actual.crop==reference.crop&&actual.coverage==reference.coverage;
 };
 for(int i=0;i<512;++i){
  switch(i%8){
   case 0:input.strip=(i*17)%147;break;
   case 1:input.popups[(i/8)%4]={i*7,i*3,90,130};break;
   case 2:input.tooltip.moveTo(i*3-120,i*2);break;
   case 3:input.osd={2300-i,300+i,80,90};break;
   case 4:input.embedded=!input.embedded;break;
   case 5:input.physicalFit={3900-i,2100-i};break;
   case 6:input.viewport={3200+i,1800-i};break;
   case 7:input.source={3800-i,2160-i};break;
  }
  if(!fresh(input))return 203;
 }
 GeometryInput boundary{{3840,2160},{3840,2160},fit,{3840,2160},{},{},{},0,false};
 boundary.popups[0]={960,960,480,480};
 const auto exact=cache.resolve(boundary);
 boundary.fitted.setWidth(std::nextafter(3840.,0.));
 if(!fresh(boundary)||cache.resolve(boundary).coverage==exact.coverage)return 204;
 cache.clear();
 if(retained.coverage!=expected||!fresh(input))return 205;
 QSurfaceFormat fmt;const bool gles=qEnvironmentVariableIsSet("MYVID_SHADER_GLES");
 if(gles){fmt.setRenderableType(QSurfaceFormat::OpenGLES);fmt.setVersion(3,0);}else{fmt.setRenderableType(QSurfaceFormat::OpenGL);fmt.setProfile(QSurfaceFormat::CoreProfile);fmt.setVersion(3,3);}
 QOpenGLContext ctx;ctx.setFormat(fmt);if(!ctx.create()||ctx.isOpenGLES()!=gles||ctx.format().majorVersion()<3||(!gles&&ctx.format().majorVersion()==3&&ctx.format().minorVersion()<3))return 4;
 QOffscreenSurface surface;surface.setFormat(ctx.format());surface.create();if(!surface.isValid()||!ctx.makeCurrent(&surface))return 5;
 auto* gl=ctx.extraFunctions();const char* renderer=(const char*)gl->glGetString(GL_RENDERER);if(!renderer||!std::strstr(renderer,"llvmpipe"))return 6;
 fprintf(stderr,"COMPACT_CONTEXT_API %s %d.%d\n",gles?"GLES":"GL",ctx.format().majorVersion(),ctx.format().minorVersion());
 auto read=[&](const char* path){QFile f(path);if(!f.open(QIODevice::ReadOnly))return QByteArray();auto code=f.readAll();if(ctx.isOpenGLES())code.replace("#version 330 core","#version 300 es\nprecision highp float;\nprecision highp int;");return code;};
 VideoProgram p;auto frag=read(":/native_video.frag");frag.insert(frag.indexOf('\n')+1,"#define MYVID_PRESENTATION_ONLY 1\n#define MYVID_NEUTRAL_COLOR 1\n");
 if(!p.addShaderFromSourceCode(QOpenGLShader::Vertex,read(":/native_video.vert"))||!p.addShaderFromSourceCode(QOpenGLShader::Fragment,frag)||!p.link()||!p.bind()){fprintf(stderr,"%s\n",qPrintable(p.log()));return 7;}
 // Relinking invalidates locations, even on the same Qt object.
 if(p.u.videoRect<0||p.u.videoRect!=p.uniformLocation("videoRect"))return 206;
 p.release();p.u.videoRect=-1;
 if(!p.link()||!p.bind()||p.u.videoRect<0||p.u.videoRect!=p.uniformLocation("videoRect"))return 207;
 p.setUniformValue("rgbFrame",0);p.setUniformValue("planeY",0);p.setUniformValue("planeUV",1);p.setUniformValue("planeV",2);p.setUniformValue("backdrop",3);p.setUniformValue("bitmapSubtitle",4);p.setUniformValue("ambientGrid",7);p.setUniformValue("compactScene",7);p.setUniformValue("ambientScratch",8);p.setUniformValue("embeddedState",9);
 p.setUniformValue("flipVideo",1);p.setUniformValue("sourceRect",QVector4D(0,0,1,1));p.setUniformValue("videoRect",QVector4D(0,0,1,1));p.setUniformValue("historyAlpha",1.f);p.setUniformValue("outputQuantization",1.f/255.f);p.release();
 QOpenGLVertexArrayObject vao;if(!vao.create())return 8;
 constexpr int W=384,H=288;int GX=20,GY=15,sourceW=W,sourceH=H,edgeOffset=0;bool radialSide=false;
 GLuint tex[2];gl->glGenTextures(2,tex);
 auto bind=[&](int n,GLuint t){gl->glActiveTexture(GL_TEXTURE0+n);gl->glBindSampler(n,0);gl->glBindTexture(GL_TEXTURE_2D,t);};
 auto filter=[&](int n,GLuint t){bind(n,t);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);};
 gl->glDisable(GL_BLEND);gl->glDisable(GL_DITHER);gl->glDisable(GL_SCISSOR_TEST);gl->glDisable(GL_DEPTH_TEST);gl->glPixelStorei(GL_UNPACK_ALIGNMENT,1);
 auto source=[&](int format,int kind){
  const bool flat=kind==1,ramp=kind==2,edge=kind==3,radial=kind>=4;
  auto radialBright=[&](int x,int y){return kind==5&&(radialSide?(y>=sourceH/2-1&&y<sourceH/2+1&&x<2):(x>=sourceW/2-1&&x<sourceW/2+1&&y<2));};
  const int cw=(sourceW+1)/2,ch=(sourceH+1)/2;
  if(!p.bind())return false;
  p.setUniformValue(p.u.pixelLayout,format?1:0);p.setUniformValue(p.u.sourceTenBit,format==2?1:0);
  gl->glUniform2i(p.u.framePixels,sourceW,sourceH);
  constexpr float kr=.2126f,kb=.0722f,kg=1-kr-kb;
  const float matrix[]={1,0,2*(1-kr),1,-2*kb*(1-kb)/kg,-2*kr*(1-kr)/kg,1,2*(1-kb),0};
  p.setUniformValue(p.u.yuvMatrix,QMatrix3x3(matrix));
  float storage=format==2?65535.f:255.f,unit=format==2?256.f:1.f;
  p.setUniformValue(p.u.yuvOffset,QVector3D(16*unit/storage,128*unit/storage,128*unit/storage));p.setUniformValue(p.u.yuvScale,QVector3D(storage/(219*unit),storage/(224*unit),storage/(224*unit)));p.release();
  filter(0,tex[0]);
  if(!format){
   std::vector<unsigned char> data(sourceW*sourceH*4);
   for(int y=0;y<sourceH;++y)for(int x=0;x<sourceW;++x){auto i=(y*sourceW+x)*4;unsigned char c=radial?(kind==6?12:radialBright(x,y)?250:32):flat?128:ramp?32+192*x/(sourceW-1):edge?(x<sourceW/2+edgeOffset?26:230):((x+y)&1?230:26);
    data[i]=kind==7?120:c;data[i+1]=kind==7?60:radial||flat||ramp||edge?c:unsigned((int(c)+x%31)/2+50);data[i+2]=kind==7?24:radial||flat||ramp||edge?c:255-c;data[i+3]=255;}
   gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA8,sourceW,sourceH,0,GL_RGBA,GL_UNSIGNED_BYTE,data.data());
  }else if(format==1){
   std::vector<unsigned char> data(sourceW*sourceH);for(int y=0;y<sourceH;++y)for(int x=0;x<sourceW;++x)data[y*sourceW+x]=radial?(radialBright(x,y)?232:44):flat?126:ramp?36+180*x/(sourceW-1):edge?(x<sourceW/2+edgeOffset?36:216):((x+y)&1?216:36);
   gl->glTexImage2D(GL_TEXTURE_2D,0,GL_R8,sourceW,sourceH,0,GL_RED,GL_UNSIGNED_BYTE,data.data());filter(1,tex[1]);std::vector<unsigned char> uv(cw*ch*2,128);gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RG8,cw,ch,0,GL_RG,GL_UNSIGNED_BYTE,uv.data());
  }else{
   std::vector<unsigned short> data(sourceW*sourceH);for(int y=0;y<sourceH;++y)for(int x=0;x<sourceW;++x)data[y*sourceW+x]=kind==8?unsigned((x<sourceW/2?401:402)*64):(radial?(radialBright(x,y)?232:44):flat?126:ramp?36+180*x/(sourceW-1):edge?(x<sourceW/2+edgeOffset?36:216):((x+y)&1?216:36))*256u;
   gl->glTexImage2D(GL_TEXTURE_2D,0,GL_R16,sourceW,sourceH,0,GL_RED,GL_UNSIGNED_SHORT,data.data());filter(1,tex[1]);std::vector<unsigned short> uv(cw*ch*2,128u*256u);
   if(kind==8)for(int y=0;y<ch;++y)for(int x=0;x<cw;++x){uv[(y*cw+x)*2]=uv[(y*cw+x)*2+1]=unsigned((x<cw/2?513:514)*64);}
   gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RG16,cw,ch,0,GL_RG,GL_UNSIGNED_SHORT,uv.data());
  }
  return gl->glGetError()==GL_NO_ERROR;
 };
 auto configure=[&](QOpenGLFramebufferObject& f,bool packed){
  if(!f.isValid()||!f.bind())return false;GLint bits=0;
  gl->glGetFramebufferAttachmentParameteriv(GL_FRAMEBUFFER,GL_COLOR_ATTACHMENT0,GL_FRAMEBUFFER_ATTACHMENT_RED_SIZE,&bits);
  filter(7,f.texture());return bits==(packed?10:8)&&gl->glGetError()==GL_NO_ERROR;
 };
 auto draw=[&](QOpenGLFramebufferObject& f,int pass,QRect crop,bool packed,bool blur){
  if(!f.bind()||!p.bind())return false;
  gl->glViewport(0,0,f.width(),f.height());
  p.setUniformValue("historyPass",pass);p.setUniformValue(p.u.compactMode,1);p.setUniformValue(p.u.compactPacked,packed?1:0);p.setUniformValue(p.u.compactOverlay,blur?1:0);
  gl->glUniform2i(p.u.compactGrid,GX,GY);gl->glUniform2i(p.u.compactOrigin,crop.x(),crop.y());gl->glUniform2i(p.u.compactSize,crop.width(),crop.height());
  gl->glUniform2i(p.u.framePixels,sourceW,sourceH);gl->glUniform2i(p.u.prefilterPixels,GX*2,GY*2);
  p.setUniformValue(p.u.backdropTexel,QVector2D(1.f/GX,1.f/GY));p.setUniformValue(p.u.targetPixels,QVector2D(f.width(),f.height()));
  vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();p.release();return gl->glGetError()==GL_NO_ERROR;
 };
 auto sample=[&](int format,QRect crop,bool packed,bool blur,int presentation=0){
  QOpenGLFramebufferObjectFormat fmt;fmt.setInternalTextureFormat(packed?GL_RGB10_A2:GL_RGBA8);
  QOpenGLFramebufferObject scene(crop.size()*2,fmt),result(crop.size(),fmt);
  if(!configure(scene,packed)||!configure(result,packed))return QImage();
  bind(7,0);bind(3,0);bind(0,tex[0]);if(format)bind(1,tex[1]);
  if(!draw(scene,3,crop,packed,blur))return QImage();
  // Reduction must depend only on the prefiltered component texture.
  // Deliberately remove both source planes. Presentation needs them again.
  bind(0,0);bind(1,0);
  bind(7,scene.texture());if(!draw(result,1,crop,packed,blur))return QImage();
  bind(0,tex[0]);if(format)bind(1,tex[1]);
  gl->glActiveTexture(GL_TEXTURE7); // leave framebuffer creation off the video units
  if(!presentation)return result.toImage();
  QOpenGLFramebufferObject out(QSize(160,120));if(!out.isValid()||!p.bind())return QImage();
  bind(3,result.texture());bind(7,scene.texture());
  p.setUniformValue(p.u.ambientHistoryMissing,0);p.setUniformValue("ambientGridEnabled",0);p.setUniformValue("backdropPhase",0);
  p.setUniformValue("compactAmbientScene",0);p.setUniformValue(p.u.overlayRadiusPx,0.f);
  p.setUniformValue(p.u.overlayStrength,(presentation==1||presentation==3)?1.f:0.f);
  p.setUniformValue(p.u.stripRect,presentation==1?QVector4D(0,0,1,1):QVector4D());
  p.setUniformValue(p.u.ambientStrength,presentation==2?.8f:0.f);
  p.setUniformValue(p.u.videoRect,presentation==2?QVector4D(0,.2f,1,.6f):QVector4D(0,0,1,1));p.release();
  if(!draw(out,0,crop,packed,blur))return QImage();auto image=out.toImage();
  if(!p.bind())return QImage();p.setUniformValue(p.u.overlayStrength,0.f);p.setUniformValue(p.u.ambientStrength,0.f);p.setUniformValue(p.u.stripRect,QVector4D());p.setUniformValue(p.u.videoRect,QVector4D(0,0,1,1));p.release();return image;
 };
 if(qEnvironmentVariableIsSet("MYVID_PRESENTATION_RECEIPT_ONLY")){
  // Real main presentation shader and client texture; deliberately fail
  // its GL draw while keeping the already uploaded texture authoritative.
  if(!source(0,7))return 100;
  QOpenGLFramebufferObject target(160,120);
  if(!target.isValid()||!target.bind())return 101;
  gl->glClearColor(0,0,0,1);gl->glClear(GL_COLOR_BUFFER_BIT);
  auto pixel=[&](){std::array<unsigned char,4> rgba{};gl->glReadPixels(80,60,1,1,GL_RGBA,GL_UNSIGNED_BYTE,rgba.data());return rgba;};
  const auto blank=pixel();
  auto paint=[&](bool bad){
   if(!target.bind()||!p.bind())return GLenum(GL_INVALID_OPERATION);
   bind(0,tex[0]);bind(3,0);bind(7,0);bind(9,0);
   p.setUniformValue("historyPass",0);p.setUniformValue("videoRect",QVector4D(0,0,1,1));p.setUniformValue("targetPixels",QVector2D(160,120));
   p.setUniformValue("embeddedEnabled",0);p.setUniformValue("externalEdgeReady",0);
   p.setUniformValue("ambientStrength",0.f);p.setUniformValue("overlayStrength",0.f);p.setUniformValue("subtitleVisible",0);
   gl->glViewport(0,0,160,120);vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,bad?-1:3);vao.release();p.release();
   return gl->glGetError();
  };
  // Baseline's unconditional pending epoch would mark this real failed
  // draw presented even though the framebuffer still contains black.
  const auto baselineError=paint(true);
  if(baselineError!=GL_INVALID_VALUE||pixel()!=blank||gl->glGetError()!=GL_NO_ERROR)return 102;
  std::printf("PRESENTATION_BASELINE_FALSE_RECEIPT error=%u blank=%u,%u,%u\n",unsigned(baselineError),blank[0],blank[1],blank[2]);
  using namespace presentation_receipt;
  Gate gate;std::uint64_t pending=0;unsigned retries=0,firstPaints=0;
  auto fail=[&](std::uint64_t upload,std::uint64_t epoch,bool current){
   pending=0;effect_retry::drainErrorBoundary([&]{return gl->glGetError();});
   if(gate.failed(upload,epoch,current)){++retries;return true;}return false;
  };
  auto commit=[&](std::uint64_t upload,std::uint64_t epoch,bool current){
   const auto receipt=gate.drawn(upload,epoch,current);
   if(receipt==Drawn::First)++firstPaints;
   if(receipt!=Drawn::None)pending=epoch;
   return receipt;
  };
  gate.candidate(1,7);
  if(paint(true)==GL_NO_ERROR||!fail(1,7,true)||pending||pixel()!=blank||retries!=1)return 103;
  if(paint(false)!=GL_NO_ERROR||commit(1,7,true)!=Drawn::First||pending!=7||firstPaints!=1)return 104;
  const auto shown=pixel();if(shown==blank||shown[0]<100||shown[1]<40||shown[2]<16)return 105;
  // Failure after a valid draw but before composition cannot keep its
  // pending epoch; only a successful same-texture retry may reissue it.
  gate.composed(1,7);pending=0;
  gate.candidate(2,7);
  if(paint(false)!=GL_NO_ERROR||commit(2,7,true)!=Drawn::First||pending!=7)return 106;
  if(paint(true)==GL_NO_ERROR||!fail(2,7,true)||pending)return 107;
  if(paint(false)!=GL_NO_ERROR||commit(2,7,true)!=Drawn::Again||pending!=7||firstPaints!=2)return 108;
  gate.composed(2,7);pending=0;
  gate.candidate(3,7);
  if(paint(true)==GL_NO_ERROR||!fail(3,7,true)||pending)return 109;
  gate.candidate(4,8);
  if(commit(3,7,false)!=Drawn::None||pending||paint(false)!=GL_NO_ERROR||commit(4,8,true)!=Drawn::First||pending!=8)return 110;
  gate.composed(4,8);pending=0;
  gate.candidate(5,8);
  if(paint(true)==GL_NO_ERROR||!fail(5,8,true)||paint(true)==GL_NO_ERROR||fail(5,8,true)||pending||commit(5,8,true)!=Drawn::None)return 111;
  gate.candidate(6,8);QOpenGLShaderProgram unlinked;
  if(unlinked.bind()||!fail(6,8,true)||pending||paint(false)!=GL_NO_ERROR||commit(6,8,true)!=Drawn::First||pending!=8)return 112;
  if(gl->glGetError()!=GL_NO_ERROR)return 113;
  std::printf("PRESENTATION_FIXED_EXACT_RETRY_PASS firstPaints=%u retries=%u shown=%u,%u,%u\n",firstPaints,retries,shown[0],shown[1],shown[2]);
  return 0;
 }
 if(qEnvironmentVariableIsSet("MYVID_BROAD_FALLBACK_ONLY")){
  QOpenGLShaderProgram raw;auto fragment=read(":/native_video.frag");
  fragment.insert(fragment.indexOf('\n')+1,"#define MYVID_PRESENTATION_ONLY 1\n#define MYVID_NEUTRAL_COLOR 1\n#define MYVID_RENDER_PASS 0\n");
  auto vertex=read(":/native_video.vert");vertex.insert(vertex.indexOf('\n')+1,"#define MYVID_RENDER_PASS 0\n");
  const QByteArray main="void main() {";if(fragment.count(main)!=1)return 114;
  fragment.replace(main,"uniform int fallbackAxis;uniform int fallbackRaw;\nvoid main() { bool vertical=fallbackAxis==1; vec2 fit=videoRect.zw*targetPixels; vec2 probeEdge=vertical?vec2(uv.x,0.):vec2(0.,uv.x); float d=uv.y*120.; vec2 at=probeEdge-(vertical?vec2(0.,d/fit.y):vec2(d/fit.x,0.)); color=vec4(fallbackRaw!=0?diffuseAmbient(at,probeEdge):ambientColor(at,probeEdge),1.);return;");
  if(!raw.addShaderFromSourceCode(QOpenGLShader::Vertex,vertex)||!raw.addShaderFromSourceCode(QOpenGLShader::Fragment,fragment)||!raw.link()){fprintf(stderr,"BROAD_SHADER_LOG %s\n",qPrintable(raw.log()));return 115;}
  const int tangent=1920,margin=120;QOpenGLFramebufferObjectFormat ef;ef.setInternalTextureFormat(GL_RGB10_A2);
  QOpenGLFramebufferObject atlas(82,4,ef),out(tangent,margin);
  if(!atlas.isValid()||!out.isValid())return 116;
  auto summary=[&](const QImage& image,int d){
   // QImage top-left rows reverse the GL output: outermost margin d=119.
   double sum=0.,var=0.;int n=0;int transition=0,maxSlope=0,previous=-1;
   for(int x=240;x<tangent-240;++x){int v=qRed(image.pixel(x,margin-1-d));sum+=v;var+=v*v;++n;if(v>=77&&v<=179)++transition;if(previous>=0)maxSlope=std::max(maxSlope,std::abs(v-previous));previous=v;}
   return std::array<double,4>{sum/n,std::sqrt(std::max(0.,var/n-sum*sum/n/n)),double(transition),double(maxSlope)};
  };
  for(int format:{0,1})for(bool vertical:{true,false})for(bool step:{true,false}){
   int sw=vertical?3840:2160,sh=vertical?2160:3840;
   const QSize target(vertical?1920:1320,vertical?1320:1920);
   const QVector4D fit=vertical?QVector4D(0,120.f/1320,1,1080.f/1320):QVector4D(120.f/1320,0,1080.f/1320,1);
   // Actual native full-range RGB and NV12 texture paths, with neutral
   // chroma so the identical luma/physical spread oracle applies to both.
   const int channels=format?1:4;
   std::vector<unsigned char> pixels(size_t(sw)*sh*channels);
   for(int y=0;y<sh;++y)for(int x=0;x<sw;++x){int a=vertical?x:y;unsigned char c=(step?a>=1920:((a/128)&1))?230:26;auto i=(size_t(y)*sw+x)*channels;pixels[i]=c;if(!format){pixels[i+1]=pixels[i+2]=c;pixels[i+3]=255;}}
   filter(0,tex[0]);gl->glTexImage2D(GL_TEXTURE_2D,0,format?GL_R8:GL_RGBA8,sw,sh,0,format?GL_RED:GL_RGBA,GL_UNSIGNED_BYTE,pixels.data());
   if(format){std::vector<unsigned char> uv(size_t(sw)*sh/2,128);filter(1,tex[1]);gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RG8,sw/2,sh/2,0,GL_RG,GL_UNSIGNED_BYTE,uv.data());}
   constexpr float kr=.2126f,kb=.0722f,kg=1-kr-kb;const float matrix[]={1,0,2*(1-kr),1,-2*kb*(1-kb)/kg,-2*kr*(1-kr)/kg,1,2*(1-kb),0};
   auto yuv=[&](QOpenGLShaderProgram& q){q.setUniformValue("yuvMatrix",QMatrix3x3(matrix));q.setUniformValue("yuvOffset",QVector3D(0,128.f/255,128.f/255));q.setUniformValue("yuvScale",QVector3D(1,1,1));};
   if(!atlas.bind()||!p.bind())return 117;
   bind(0,tex[0]);if(format)bind(1,tex[1]);bind(9,0);p.setUniformValue("pixelLayout",format);yuv(p);p.setUniformValue("flipVideo",1);p.setUniformValue("sourceRect",QVector4D(0,0,1,1));
   p.setUniformValue("historyPass",8);p.setUniformValue("externalEdgeAxis",vertical?1:2);p.setUniformValue("embeddedEnabled",0);p.setUniformValue("embeddedPreviousValid",0);p.setUniformValue("embeddedReproject",0);p.setUniformValue("embeddedSuppress",0);
   p.setUniformValue("edgeHistoryAlpha",1.f);p.setUniformValue("edgeHistoryFastAlpha",1.f);p.setUniformValue("edgeHistoryLevels",1023.f);
   p.setUniformValue("videoRect",fit);p.setUniformValue("targetPixels",QVector2D(target.width(),target.height()));gl->glUniform2i(p.uniformLocation("framePixels"),sw,sh);
   gl->glViewport(0,0,82,4);vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();p.release();if(gl->glGetError()!=GL_NO_ERROR)return 118;
   filter(9,atlas.texture());
   std::array<QImage,4> images;
   for(int rawMode:{1,0})for(int retained:{0,1}){
    if(!out.bind()||!raw.bind())return 119;
    bind(0,tex[0]);if(format)bind(1,tex[1]);bind(9,atlas.texture());raw.setUniformValue("rgbFrame",0);raw.setUniformValue("planeY",0);raw.setUniformValue("planeUV",1);raw.setUniformValue("embeddedState",9);raw.setUniformValue("pixelLayout",format);yuv(raw);raw.setUniformValue("flipVideo",1);raw.setUniformValue("sourceRect",QVector4D(0,0,1,1));
    raw.setUniformValue("historyPass",0);raw.setUniformValue("embeddedEnabled",0);raw.setUniformValue("externalEdgeReady",retained);raw.setUniformValue("externalEdgeAxis",vertical?1:2);raw.setUniformValue("ambientHistoryMissing",1);raw.setUniformValue("compactMode",0);raw.setUniformValue("ambientStrength",.8f);
    raw.setUniformValue("videoRect",fit);raw.setUniformValue("targetPixels",QVector2D(target.width(),target.height()));raw.setUniformValue("fallbackAxis",vertical?1:2);raw.setUniformValue("fallbackRaw",rawMode);
    gl->glViewport(0,0,tangent,margin);vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);gl->glFinish();
    // Software GL draw receipt only: no readback/compilation in timed
    // section and same synthetic shape and source for both arms.
    if(rawMode){std::array<qint64,3> micros{};for(auto& us:micros){QElapsedTimer timer;timer.start();gl->glDrawArrays(GL_TRIANGLES,0,3);gl->glFinish();us=timer.nsecsElapsed()/1000;}std::sort(micros.begin(),micros.end());printf("BROAD_FALLBACK_DRAW_PROXY format=%d axis=%s pattern=%s atlas=%d median_us=%lld\n",format,vertical?"top":"side",step?"step":"stripe",retained,(long long)micros[1]);}
    vao.release();raw.release();if(gl->glGetError()!=GL_NO_ERROR)return 120;
    images[rawMode*2+retained]=out.toImage();if(images[rawMode*2+retained].isNull())return 121;
   }
   for(int d:{0,8,30,60,119}){
    const auto a=summary(images[2],d),b=summary(images[3],d),c=summary(images[0],d),e=summary(images[1],d);
    printf("BROAD_FALLBACK format=%d axis=%s pattern=%s distance=%d rawStd=%.2f/%.2f rawTransition=%.0f/%.0f rawSlope=%.0f/%.0f perceptualStd=%.2f/%.2f perceptualSlope=%.0f/%.0f\n",format,vertical?"top":"side",step?"step":"stripe",d,a[1],b[1],a[2],b[2],a[3],b[3],c[1],e[1],c[3],e[3]);
    // The near edge must keep detail. Across the broad margin the
    // fallback is an approximation, not another exact area reducer;
    // reject the old narrow rays, abrupt adjacent slopes and dark tail
    // columns while keeping genuine broad step transitions.
    if(d==0){int maximum=0;for(int x=0;x<tangent;++x)maximum=std::max(maximum,std::abs(qRed(images[2].pixel(x,margin-1))-qRed(images[3].pixel(x,margin-1))));printf("BROAD_NEAR_MAX_DIFF %d\n",maximum);if(maximum>4)return 122;}
    if(step&&d>=30&&(std::abs(a[2]-b[2])>8||a[3]>b[3]+1))return 123;
    if(!step&&d>=30&&(a[3]>b[3]+1||c[3]>e[3]+1))return 124;
    if(!step&&d==60&&(a[1]>16.||c[1]>10.))return 125;
    if(!step&&d==119&&(a[1]>4.||c[1]>2.||c[3]>1.))return 126;
   }
  }
  puts("BROAD_PHYSICAL_FALLBACK_PASS");return 0;
 }
 const bool directChromaOnly=qEnvironmentVariableIsSet("MYVID_DIRECT_CHROMA_ONLY");
 if(qEnvironmentVariableIsSet("MYVID_EDGE_CHROMA_ONLY")||directChromaOnly){
  // Raw edge-strip oracle before color conversion: alternating chroma
  // sites expose the midpoint alias of centered 4:2:0. Verify exact
  // weighted luma-center integration independently of final ambience.
  GLuint vPlane=0;gl->glGenTextures(1,&vPlane);
  QOpenGLFramebufferObjectFormat ef;ef.setInternalTextureFormat(GL_RGB10_A2);
  QOpenGLFramebufferObject edge(82,4,ef),directTarget(1,1,ef);
  if(!configure(edge,true))return 90;
  std::unique_ptr<QOpenGLShaderProgram> directProgram;
  if(directChromaOnly){
   directProgram=std::make_unique<QOpenGLShaderProgram>();
   auto fragment=read(":/native_video.frag");
   fragment.insert(fragment.indexOf('\n')+1,"#define MYVID_PRESENTATION_ONLY 1\n#define MYVID_NEUTRAL_COLOR 1\n");
   const QByteArray main="void main() {";
   if(fragment.count(main)!=1)return 95;
   // Call the production source-line function itself, before the
   // perceptual gain/output rounding. Identity YUV matrix exposes raw
   // normalized components for a numerical oracle, not a fake filter.
   fragment.replace(main,"uniform vec4 directProbe;\nvoid main() { color=vec4(radialContentLine(externalEdgeAxis==1,directProbe.x,directProbe.y,directProbe.z,targetPixels,int(directProbe.w)),1.);return;");
   auto& raw=*directProgram;
   if(!raw.addShaderFromSourceCode(QOpenGLShader::Vertex,read(":/native_video.vert"))||
      !raw.addShaderFromSourceCode(QOpenGLShader::Fragment,fragment)||!raw.link()||!raw.bind())return 95;
   raw.setUniformValue("rgbFrame",0);raw.setUniformValue("planeY",0);raw.setUniformValue("planeUV",1);raw.setUniformValue("planeV",2);
   raw.setUniformValue("flipVideo",1);raw.setUniformValue("sourceRect",QVector4D(0,0,1,1));
   raw.setUniformValue("yuvMatrix",QMatrix3x3());raw.setUniformValue("yuvOffset",QVector3D());raw.setUniformValue("yuvScale",QVector3D(1,1,1));raw.release();
   if(!configure(directTarget,true))return 96;
  }
  for(bool vertical:{true,false})for(bool odd:{false,true})for(int layout:{1,2,3}){
   const bool ten=layout==3;const int along=160+int(odd),normal=128+int(odd);
   const int sw=vertical?along:normal,sh=vertical?normal:along,cw=(sw+1)/2,ch=(sh+1)/2;
   const int cn=vertical?cw:ch;
   auto uvCode=[&](int k){return (k&1)?(ten?960:240):(ten?64:16);};
   auto logicalSite=[&](int x,int y){return vertical?x:ch-1-y;};
   filter(0,tex[0]);filter(1,tex[1]);
   if(ten){
    std::vector<unsigned short> y(sw*sh,512u*64u),uv(cw*ch*2);
    filter(0,tex[0]);gl->glTexImage2D(GL_TEXTURE_2D,0,GL_R16,sw,sh,0,GL_RED,GL_UNSIGNED_SHORT,y.data());
    for(int yy=0;yy<ch;++yy)for(int xx=0;xx<cw;++xx){
     const auto at=(yy*cw+xx)*2;uv[at]=unsigned(uvCode(logicalSite(xx,yy))*64);uv[at+1]=512u*64u;
    }
    filter(1,tex[1]);gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RG16,cw,ch,0,GL_RG,GL_UNSIGNED_SHORT,uv.data());
   }else{
    std::vector<unsigned char> y(sw*sh,126),uv(cw*ch*(layout==1?2:1));
    filter(0,tex[0]);gl->glTexImage2D(GL_TEXTURE_2D,0,GL_R8,sw,sh,0,GL_RED,GL_UNSIGNED_BYTE,y.data());
    for(int yy=0;yy<ch;++yy)for(int xx=0;xx<cw;++xx){
     const auto at=(yy*cw+xx)*(layout==1?2:1);uv[at]=unsigned(uvCode(logicalSite(xx,yy)));
     if(layout==1)uv[at+1]=128;
    }
    filter(1,tex[1]);gl->glTexImage2D(GL_TEXTURE_2D,0,layout==1?GL_RG8:GL_R8,cw,ch,0,layout==1?GL_RG:GL_RED,GL_UNSIGNED_BYTE,uv.data());
    if(layout==2){std::vector<unsigned char> v(cw*ch,128);filter(2,vPlane);gl->glTexImage2D(GL_TEXTURE_2D,0,GL_R8,cw,ch,0,GL_RED,GL_UNSIGNED_BYTE,v.data());}
   }
   if(gl->glGetError()!=GL_NO_ERROR)return 91;
   if(directChromaOnly){
    auto& raw=*directProgram;unsigned worst=0,count=0;
    if(!directTarget.bind()||!raw.bind())return 96;
    bind(0,tex[0]);bind(1,tex[1]);if(layout==2)bind(2,vPlane);
    raw.setUniformValue("pixelLayout",layout==2?2:1);raw.setUniformValue("externalEdgeAxis",vertical?1:2);
    raw.setUniformValue("targetPixels",QVector2D(sw,sh));
    gl->glViewport(0,0,1,1);
    for(int crop:{0,3})for(double distance:{1.5,4.,12.})for(int i:{1,2,7,8,27,28,63,64})for(double phase:{.25,.75}){
     const int n=along-2*crop;
     const double z=i+phase,at=(z+.5)/n;
     const double sigma=std::clamp(std::max(distance,1.5),.5,6.),support=std::min(12.5,2.5*sigma);
     double sum=0.,weight=0.;
     for(int k=-12;k<=13;++k){
      const int cell=int(std::floor(z))+k;
      const double t=(cell-z)/support,w=std::pow(std::max(0.,1.-t*t),2.);
      const int luma=crop+std::clamp(cell,0,n-1);
      const double cz=std::clamp((luma+.5)*cn/double(along)-.5,0.,double(cn-1));
      const int first=int(std::floor(cz)),last=std::min(first+1,cn-1);
      const double sample=uvCode(first)*(1.-(cz-first))+uvCode(last)*(cz-first);
      sum+=w*sample;weight+=w;
     }
     const int expected=qRound((sum/weight)*(ten?64./65535.:1./255.)*1023.);
     raw.setUniformValue("directProbe",QVector4D(float(at),.5f/normal,float(distance),float(crop)));
     vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();
     GLuint value=0;gl->glReadPixels(0,0,1,1,GL_RGBA,GL_UNSIGNED_INT_2_10_10_10_REV,&value);
     if(gl->glGetError()!=GL_NO_ERROR)return 97;
     const unsigned actual=(value>>10)&1023u,error=unsigned(std::abs(int(actual)-expected));
     ++count;worst=std::max(worst,error);
     // R8/RG8 interpolation at luma centers may quantize a weighted
     // sample to an adjacent 8-bit code; tolerate that actual precision,
     // not the large midpoint chroma-knot alias under test.
     if(error>3){
      std::printf("DIRECT_CHROMA_ORACLE_FAIL axis=%s odd=%d layout=%d crop=%d distance=%.1f z=%.2f expected=%d actual=%u\n",vertical?"vertical":"horizontal",odd,layout,crop,distance,z,expected,actual);
      return 98;
     }
    }
    raw.release();std::printf("DIRECT_CHROMA_ORACLE_PASS axis=%s odd=%d layout=%d probes=%u max_code_error=%u\n",vertical?"vertical":"horizontal",odd,layout,count,worst);continue;
   }
   if(!edge.bind()||!p.bind())return 91;
   bind(0,tex[0]);bind(1,tex[1]);if(layout==2)bind(2,vPlane);bind(9,0);
   p.setUniformValue("pixelLayout",layout==2?2:1);p.setUniformValue("sourceTenBit",int(ten));
   const float storage=ten?65535.f:255.f,unit=ten?256.f:1.f;
   p.setUniformValue("yuvOffset",QVector3D(16*unit/storage,128*unit/storage,128*unit/storage));
   p.setUniformValue("yuvScale",QVector3D(storage/(219*unit),storage/(224*unit),storage/(224*unit)));
   constexpr float kr=.2126f,kb=.0722f,kg=1-kr-kb;const float m[]={1,0,2*(1-kr),1,-2*kb*(1-kb)/kg,-2*kr*(1-kr)/kg,1,2*(1-kb),0};
   p.setUniformValue("yuvMatrix",QMatrix3x3(m));
   gl->glUniform2i(p.uniformLocation("framePixels"),sw,sh);
   p.setUniformValue("historyPass",8);p.setUniformValue("externalEdgeAxis",vertical?1:2);
   p.setUniformValue("embeddedPreviousValid",0);p.setUniformValue("embeddedEnabled",0);p.setUniformValue("embeddedSuppress",0);p.setUniformValue("embeddedReproject",0);
   p.setUniformValue("edgeHistoryAlpha",1.f);p.setUniformValue("edgeHistoryFastAlpha",1.f);p.setUniformValue("edgeHistoryLevels",1023.f);
   const QSize target(sw+(vertical?0:20),sh+(vertical?20:0));
   p.setUniformValue("videoRect",vertical?QVector4D(0,10.f/target.height(),1,float(sh)/target.height()):QVector4D(10.f/target.width(),0,float(sw)/target.width(),1));
   p.setUniformValue("targetPixels",QVector2D(target.width(),target.height()));
   gl->glViewport(0,0,82,4);vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();p.release();
   if(gl->glGetError()!=GL_NO_ERROR)return 92;
   const int n=std::min(along,std::min(80,int(std::floor(6.*along/10.+.0001))));
   unsigned worst=0;
   for(int k=0;k<n;++k){
    const int lo=k*along/n,hi=(k+1)*along/n;
    double sum=0.;
    for(int i=lo;i<hi;++i){
     const double z=std::clamp((i+.5)*cn/double(along)-.5,0.,double(cn-1));
     const int first=int(std::floor(z)),last=std::min(first+1,cn-1);
     sum+=uvCode(first)*(1.-(z-first))+uvCode(last)*(z-first);
    }
    const double normalized=(sum/(hi-lo))*(ten?64./65535.:1./255.);
    const int expected=qRound(normalized*1023.);
    GLuint raw=0;gl->glReadPixels(k+2,vertical?0:2,1,1,GL_RGBA,GL_UNSIGNED_INT_2_10_10_10_REV,&raw);
    const unsigned actual=(raw>>10)&1023u;
    const unsigned error=unsigned(std::abs(int(actual)-expected));
    worst=std::max(worst,error);
    if(error>1){
     std::printf("EDGE_CHROMA_ORACLE_FAIL axis=%s odd=%d layout=%d bin=%d interval=%d:%d expected=%d actual=%u\n",vertical?"vertical":"horizontal",odd,layout,k,lo,hi,expected,actual);
     return 93;
    }
   }
   if(gl->glGetError()!=GL_NO_ERROR)return 94;
   std::printf("EDGE_CHROMA_ORACLE_PASS axis=%s odd=%d layout=%d bins=%d max_code_error=%u\n",vertical?"vertical":"horizontal",odd,layout,n,worst);
  }
  gl->glDeleteTextures(1,&vPlane);return 0;
 }
 if(qEnvironmentVariableIsSet("MYVID_COMPACT_ERROR_ONLY")){
  // The actual compact/edge shaders, exact resource budget and real GL
  // error flags. No media, renderer process, GPU or driver interference.
  if(!source(0,7))return 80;
  const QRect crop(0,0,GX,GY);
  QOpenGLFramebufferObjectFormat fmt;fmt.setInternalTextureFormat(GL_RGB10_A2);
  auto scene=std::make_unique<QOpenGLFramebufferObject>(crop.size()*2,fmt);
  auto history=std::make_unique<QOpenGLFramebufferObject>(crop.size(),fmt);
  QOpenGLFramebufferObject edge(82,4,fmt);
  if(!configure(*scene,true)||!configure(*history,true)||!configure(edge,true))return 81;
  auto compactDraw=[&](){
   bind(7,0);bind(3,0);bind(0,tex[0]);
   if(!draw(*scene,3,crop,true,true))return false;
   bind(7,scene->texture());return draw(*history,1,crop,true,true);
  };
  auto edgeDraw=[&](){
   if(!edge.bind()||!p.bind())return GLenum(GL_INVALID_OPERATION);
   bind(0,tex[0]);bind(9,0);
   p.setUniformValue("historyPass",8);p.setUniformValue("externalEdgeAxis",1);
   p.setUniformValue("embeddedPreviousValid",0);p.setUniformValue("embeddedEnabled",0);
   p.setUniformValue("embeddedSuppress",0);p.setUniformValue("embeddedReproject",0);
   p.setUniformValue("edgeHistoryAlpha",1.f);p.setUniformValue("edgeHistoryFastAlpha",1.f);p.setUniformValue("edgeHistoryLevels",1023.f);
   p.setUniformValue("videoRect",QVector4D(0,96.f/(H+192),1,float(H)/(H+192)));
   p.setUniformValue("targetPixels",QVector2D(W,H+192));
   gl->glViewport(0,0,82,4);vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();p.release();
   return gl->glGetError();
  };
  auto edgePixel=[&](){GLuint pixel=0;gl->glReadPixels(4,0,1,1,GL_RGBA,GL_UNSIGNED_INT_2_10_10_10_REV,&pixel);return pixel;};
  if(!compactDraw())return 82;
  // The previous steady (validate=false) path omitted its owned error
  // receipt. Inject a real invalid GL operation at that exact boundary.
  gl->glEnable(0xffffffffu);
  const bool validate=false;
  if(validate&&gl->glGetError()!=GL_NO_ERROR)return 83;
  const auto baselineError=edgeDraw();
  const GLuint baselinePixel=edgePixel();
  if(baselineError!=GL_INVALID_ENUM||!(baselinePixel&1023u)||gl->glGetError()!=GL_NO_ERROR)return 84;
  std::printf("COMPACT_STEADY_BASELINE_EDGE_FALSE_FAILURE error=%u pixel=%u\n",unsigned(baselineError),baselinePixel);
  if(!compactDraw())return 85;
  gl->glEnable(0xffffffffu);
  effect_retry::CompactErrorFence fence;
  effect_retry::CompactGate compact;compact.setOwner(effect_retry::OverlayOwner::Popup,true);
  effect_retry::Gate edgeGate;
  unsigned reads=0,retirements=0;
  auto readError=[&](){++reads;return gl->glGetError();};
  const auto boundary=effect_retry::finishCompactDraw(readError,[&](){
   ++retirements;history.reset();scene.reset();compact.fail(1);
   return fence.afterFailure(readError);
  });
  if(boundary.committed||!boundary.edgeSafe||history||scene||retirements!=1||compact.admits(true,1)||!edgeGate.admits(1))return 86;
  if(edgeDraw()!=GL_NO_ERROR||edgePixel()!=baselinePixel||gl->glGetError()!=GL_NO_ERROR)return 87;
  edgeGate.success();
  if(edgeGate.failures||!compact.admits(true,3))return 88;
  std::printf("COMPACT_STEADY_FIXED_EDGE_SUCCESS retired=%u queries=%u pixel=%u\n",retirements,reads,baselinePixel);
  return 0;
 }
 if(qEnvironmentVariableIsSet("MYVID_RADIAL_AMBIENT_ONLY")){

  const bool remaining=qEnvironmentVariableIsSet("MYVID_RADIAL_GL_REMAINING");
  if(remaining&&gles)return 39;
  const auto withDetector=nominalBytes(grid({3840,2160},{3840,2160},embeddedBytes));
  if(!fitsBudget(withDetector,embeddedBytes)||!fitsBudget(withDetector,embeddedBytes,budgetBytes-withDetector-embeddedBytes)||
     fitsBudget(withDetector,embeddedBytes,budgetBytes-withDetector-embeddedBytes+1)||
     fitsBudget(budgetBytes,embeddedBytes)||!fitsBudget(0,0,4u*3600u))return 40;
  std::unique_ptr<QOpenGLShaderProgram> prequant;
  auto radialPaint=[&](int format,bool enabled,bool overlay=false,bool checkRaw=false,float scale=1.f,bool checkTemporal=false,std::array<unsigned,3>* measured=nullptr,std::vector<float>* precision=nullptr){
   const QRect crop(0,0,GX,GY);
   QOpenGLFramebufferObjectFormat f;f.setInternalTextureFormat(GL_RGB10_A2);
   QOpenGLFramebufferObjectFormat rf;rf.setInternalTextureFormat(GL_RGB10_A2);
   QOpenGLFramebufferObject edge(82,4,rf);
   if(!edge.isValid()||!edge.bind()||!p.bind())return QImage();
   GLint r=0,g=0,b=0;gl->glGetFramebufferAttachmentParameteriv(GL_FRAMEBUFFER,GL_COLOR_ATTACHMENT0,GL_FRAMEBUFFER_ATTACHMENT_RED_SIZE,&r);
   gl->glGetFramebufferAttachmentParameteriv(GL_FRAMEBUFFER,GL_COLOR_ATTACHMENT0,GL_FRAMEBUFFER_ATTACHMENT_GREEN_SIZE,&g);
   gl->glGetFramebufferAttachmentParameteriv(GL_FRAMEBUFFER,GL_COLOR_ATTACHMENT0,GL_FRAMEBUFFER_ATTACHMENT_BLUE_SIZE,&b);
   if(r!=10||g!=10||b!=10)return QImage();
   bind(0,tex[0]);if(format)bind(1,tex[1]);bind(9,0);
   p.setUniformValue("historyPass",8);p.setUniformValue("externalEdgeAxis",radialSide?2:1);
   p.setUniformValue("embeddedPreviousValid",0);p.setUniformValue("embeddedEnabled",0);
   p.setUniformValue("edgeHistoryAlpha",1.f);p.setUniformValue("edgeHistoryFastAlpha",1.f);p.setUniformValue("edgeHistoryLevels",1023.f);
   const QSize physical(qRound((sourceW+(radialSide?192:0))*scale),qRound((sourceH+(radialSide?0:192))*scale));
   const QVector4D fit=radialSide?QVector4D(96.f/(sourceW+192),0,float(sourceW)/(sourceW+192),1):QVector4D(0,96.f/(sourceH+192),1,float(sourceH)/(sourceH+192));
   p.setUniformValue("videoRect",fit);p.setUniformValue("targetPixels",QVector2D(physical.width(),physical.height()));
   gl->glViewport(0,0,82,4);vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();p.release();
   if(gl->glGetError()!=GL_NO_ERROR)return QImage();
   if(measured){
    // A uniform strip must be one of the two adjacent representable
    // RGB10 codes. Actual llvmpipe 60/255 -> 240/1023 (not nearest
    // 241) demonstrates attachment rounding need not be nearest.
    // The perceptual oracle uses measured stored codes,
    // not a hypothetical unquantized source or guessed driver precision.
    GLuint a=0,b=0;
    gl->glReadPixels(4,0,1,1,GL_RGBA,GL_UNSIGNED_INT_2_10_10_10_REV,&a);
    gl->glReadPixels(20,0,1,1,GL_RGBA,GL_UNSIGNED_INT_2_10_10_10_REV,&b);
    if(gl->glGetError()!=GL_NO_ERROR)return QImage();
    for(int k=0;k<3;++k){(*measured)[k]=(a>>(10*k))&1023u;if((*measured)[k]!=((b>>(10*k))&1023u))return QImage();}
   }
   if(checkTemporal){
    // Exact old packed strip and new code-12 source. Half mix and
    // epoch/geometry reset use the same production prepass uniforms.
    QOpenGLFramebufferObject old(82,4,rf);
    if(!old.isValid()||!old.bind())return QImage();
    gl->glViewport(0,0,82,4);gl->glClearColor(.4f,.4f,.4f,1.f);gl->glClear(GL_COLOR_BUFFER_BIT);
    // An all-.4 clear also sets both detector descriptors to bogus eligible
    // values. Verify real readback and fail-closed reset for that invalid prior,
    // rather than expecting it to mix across ambiguous encoded evidence.
    std::array<GLuint,2> invalid{};GLuint oldStrip=0;
    gl->glReadPixels(0,0,2,1,GL_RGBA,GL_UNSIGNED_INT_2_10_10_10_REV,invalid.data());
    gl->glReadPixels(4,0,1,1,GL_RGBA,GL_UNSIGNED_INT_2_10_10_10_REV,&oldStrip);
    auto byte=[](GLuint v,int shift){return int((((v>>shift)&1023u)*255u+511u)/1023u);};
    for(auto v:invalid)if(byte(v,0)+256*byte(v,10)<=0||byte(v,20)<23)return QImage();
    if(!edge.bind()||!p.bind())return QImage();filter(9,old.texture());
    p.setUniformValue("embeddedPreviousValid",1);p.setUniformValue("edgeHistoryAlpha",.5f);p.setUniformValue("edgeHistoryFastAlpha",.5f);
    vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();p.release();
    GLuint rejected=0;gl->glReadPixels(4,0,1,1,GL_RGBA,GL_UNSIGNED_INT_2_10_10_10_REV,&rejected);
    fprintf(stderr,"RADIAL_INVALID_PRIOR depth=%d/%d confidence=%d/%d strip=%u reset=%u\n",
        byte(invalid[0],0)+256*byte(invalid[0],10),byte(invalid[1],0)+256*byte(invalid[1],10),
        byte(invalid[0],20),byte(invalid[1],20),oldStrip&1023u,rejected&1023u);
    if((rejected&1023u)!=unsigned(qRound(12.*1023./255.))||gl->glGetError()!=GL_NO_ERROR)return QImage();
    // Clear only the two descriptor columns, retaining exactly the synthetic
    // old color strip. This is a valid external-margin prior with no baked bars.
    bind(9,0);if(!old.bind())return QImage();
    gl->glEnable(GL_SCISSOR_TEST);gl->glScissor(0,0,2,4);gl->glClearColor(0,0,0,0);gl->glClear(GL_COLOR_BUFFER_BIT);gl->glDisable(GL_SCISSOR_TEST);
    std::array<GLuint,2> valid{};GLuint retained=0;
    gl->glReadPixels(0,0,2,1,GL_RGBA,GL_UNSIGNED_INT_2_10_10_10_REV,valid.data());
    gl->glReadPixels(4,0,1,1,GL_RGBA,GL_UNSIGNED_INT_2_10_10_10_REV,&retained);
    if(valid[0]||valid[1]||retained!=oldStrip||gl->glGetError()!=GL_NO_ERROR)return QImage();
    if(!edge.bind()||!p.bind())return QImage();filter(9,old.texture());
    vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();p.release();
    GLuint blended=0;gl->glReadPixels(4,0,1,1,GL_RGBA,GL_UNSIGNED_INT_2_10_10_10_REV,&blended);
    const int target=qRound((qRound(.4*1023.)+12.*1023./255.)*.5);
    if(std::abs(int(blended&1023u)-target)>1)return QImage();
    if(!p.bind())return QImage();bind(9,0);
    p.setUniformValue("embeddedPreviousValid",0);p.setUniformValue("edgeHistoryAlpha",1.f);p.setUniformValue("edgeHistoryFastAlpha",1.f);
    vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();p.release();
    GLuint reset=0;gl->glReadPixels(4,0,1,1,GL_RGBA,GL_UNSIGNED_INT_2_10_10_10_REV,&reset);
    if((reset&1023u)!=unsigned(qRound(12.*1023./255.))||gl->glGetError()!=GL_NO_ERROR)return QImage();
    puts("VID_RADIAL_TEMPORAL_MIX_RESET_PASS");
   }
   if(checkRaw){
    GLuint a=0,b=0;gl->glReadPixels(4,0,1,1,GL_RGBA,GL_UNSIGNED_INT_2_10_10_10_REV,&a);gl->glReadPixels(20,0,1,1,GL_RGBA,GL_UNSIGNED_INT_2_10_10_10_REV,&b);
    auto exact=[](GLuint x,unsigned y,unsigned uv){return (x&1023u)==y&&((x>>10)&1023u)==uv&&((x>>20)&1023u)==uv;};
    if(gl->glGetError()!=GL_NO_ERROR||!exact(a,401,513)||!exact(b,402,514))return QImage();
    puts("VID_RADIAL_P010_RAW10_401_402_513_514_PASS");
   }
   // Optional ordinary popup blur keeps using the independent compact
   // attachments; edge strip sampled at presentation is identical.
   std::unique_ptr<QOpenGLFramebufferObject> scene,result;
   if(overlay){
    scene=std::make_unique<QOpenGLFramebufferObject>(crop.size()*2,f);
    result=std::make_unique<QOpenGLFramebufferObject>(crop.size(),f);
    if(!configure(*scene,true)||!configure(*result,true))return QImage();
    bind(7,0);bind(3,0);if(!draw(*scene,3,crop,true,true))return QImage();
    bind(7,scene->texture());if(!draw(*result,1,crop,true,true))return QImage();
    bind(3,result->texture());bind(7,scene->texture());
   }else{bind(3,0);bind(7,0);}
   QOpenGLFramebufferObject out(physical);if(!out.isValid()||!out.bind()||!p.bind())return QImage();
   GLint outputBits=0;gl->glGetFramebufferAttachmentParameteriv(GL_FRAMEBUFFER,GL_COLOR_ATTACHMENT0,GL_FRAMEBUFFER_ATTACHMENT_RED_SIZE,&outputBits);
   if(outputBits!=8||gl->glGetError()!=GL_NO_ERROR)return QImage();
   filter(9,edge.texture());p.setUniformValue("ambientHistoryMissing",overlay?0:1);
   p.setUniformValue("compactAmbientScene",0);p.setUniformValue("embeddedEnabled",0);
   p.setUniformValue("externalEdgeReady",enabled?1:0);
   p.setUniformValue("overlayStrength",overlay?1.f:0.f);p.setUniformValue("ambientStrength",enabled?.8f:0.f);
   p.setUniformValue("overlayRect",overlay?QVector4D(.38f,.38f,.24f,.24f):QVector4D());
   p.setUniformValue("videoRect",radialSide?QVector4D(96.f/(sourceW+192),0,float(sourceW)/(sourceW+192),1):QVector4D(0,96.f/(sourceH+192),1,float(sourceH)/(sourceH+192)));p.release();
   if(!draw(out,0,crop,true,overlay))return QImage();
   const auto actual=out.toImage();
   if(precision){
    // Synthetic diagnostic only: exact QRC program except one final
    // ambient stochastic-quantization expression. The shader still runs
    // every source/strip/radial/transfer computation identically.
    if(format||overlay||!enabled)return QImage();
    if(!prequant){
     QByteArray rawFrag=frag;
     const QByteArray quant="color=vec4(clamp(floor(clamp(c,0.0,1.0)/q+random)*q,0.0,1.0),1.0);";
     if(rawFrag.count(quant)!=1)return QImage();
     rawFrag.replace(quant,"color=vec4(clamp(c,0.0,1.0),1.0);");
     prequant=std::make_unique<QOpenGLShaderProgram>();
     if(!prequant->addShaderFromSourceCode(QOpenGLShader::Vertex,read(":/native_video.vert"))||
        !prequant->addShaderFromSourceCode(QOpenGLShader::Fragment,rawFrag)||!prequant->link()){
      fprintf(stderr,"RADIAL_PREQUANT_SHADER_FAILED %s\n",qPrintable(prequant->log()));return QImage();}
    }
    QOpenGLFramebufferObjectFormat ff;ff.setInternalTextureFormat(GL_RGBA32F);
    QOpenGLFramebufferObject raw(physical,ff);
    if(!raw.isValid()||!raw.bind()||!prequant->bind()){fprintf(stderr,"RADIAL_PREQUANT_RGBA32F_UNAVAILABLE\n");return QImage();}
    for(GLenum channel:{GL_FRAMEBUFFER_ATTACHMENT_RED_SIZE,GL_FRAMEBUFFER_ATTACHMENT_GREEN_SIZE,GL_FRAMEBUFFER_ATTACHMENT_BLUE_SIZE}){
     GLint bits=0;gl->glGetFramebufferAttachmentParameteriv(GL_FRAMEBUFFER,GL_COLOR_ATTACHMENT0,channel,&bits);
     if(bits!=32){fprintf(stderr,"RADIAL_PREQUANT_RGBA32F_BITS=%d\n",bits);return QImage();}
    }
    bind(0,tex[0]);filter(9,edge.texture());
    auto& q=*prequant;
    q.setUniformValue("rgbFrame",0);q.setUniformValue("planeY",0);q.setUniformValue("embeddedState",9);
    q.setUniformValue("pixelLayout",0);q.setUniformValue("sourceTenBit",0);q.setUniformValue("flipVideo",1);
    q.setUniformValue("sourceRect",QVector4D(0,0,1,1));q.setUniformValue("videoRect",fit);
    q.setUniformValue("targetPixels",QVector2D(physical.width(),physical.height()));
    q.setUniformValue("historyPass",0);q.setUniformValue("embeddedEnabled",0);q.setUniformValue("externalEdgeReady",1);
    q.setUniformValue("compactMode",1);q.setUniformValue("ambientHistoryMissing",1);
    q.setUniformValue("ambientStrength",.8f);q.setUniformValue("overlayStrength",0.f);
    q.setUniformValue("outputQuantization",1.f/255.f);q.setUniformValue("subtitleVisible",0);q.setUniformValue("preserveMargins",0);
    gl->glViewport(0,0,physical.width(),physical.height());gl->glDisable(GL_BLEND);gl->glDisable(GL_DITHER);
    vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();q.release();
    precision->resize(size_t(physical.width())*physical.height()*4);
    gl->glReadPixels(0,0,physical.width(),physical.height(),GL_RGBA,GL_FLOAT,precision->data());
    if(gl->glGetError()!=GL_NO_ERROR){fprintf(stderr,"RADIAL_PREQUANT_READBACK_FAILED\n");return QImage();}
    puts("VID_RADIAL_PREQUANT_RGBA32F_PASS");
   }
   return actual;
  };
  // Immutable prior GL status55 actual RGB horizontal radii; wrapper
  // verifies exact prior body SHA before this remaining-only selector.
  std::array<double,3> referenceRGB=remaining?std::array<double,3>{6.267,23.839,76.431}:std::array<double,3>{};
  if(!remaining)for(int format:{0,1,2}){
   std::array<double,3> horizontal{};
   for(bool side:{false,true}){
   radialSide=side;sourceW=side?H:W;sourceH=side?W:H;GX=side?6:8;GY=side?8:6;
   if(!source(format,4))return 41;const auto base=radialPaint(format,true);
   if(!source(format,5))return 42;const auto off=radialPaint(format,false),on=radialPaint(format,true),withPopup=radialPaint(format,true,true);
   if(base.isNull()||off.isNull()||on.isNull()||withPopup.isNull())return 43;
   for(int y=0;y<on.height();++y)for(int x=0;x<on.width();++x){
    const bool margin=side?(x<96||x>=96+sourceW):(y<96||y>=96+sourceH);
    if(margin&&on.pixelColor(x,y)!=withPopup.pixelColor(x,y))return 50;
   }
   // Entire actual raster, including first and last rows, is exactly the
   // same with ambience enabled. No edge-shaving seam workaround.
   for(int y=side?0:96;y<(side?sourceH:96+sourceH);++y)for(int x=side?96:0;x<(side?96+sourceW:sourceW);++x)if(off.pixelColor(x,y)!=on.pixelColor(x,y))return 44;
   double prior=-1.;int index=0;
   for(int d:{2,24,78}){
    std::array<int,W> excess{};int peak=0,previous=0,strongRuns=0;double sum=0.,moment=0.;
    for(int x=0;x<W;++x){const QPoint q=side?QPoint(96-d,x):QPoint(x,96-d);int delta=std::max(0,on.pixelColor(q).red()-base.pixelColor(q).red());excess[x]=delta;
     const double dx=x+.5-W*.5;sum+=delta;moment+=delta*dx*dx;peak=std::max(peak,delta);}
    if(sum<=0||peak<=0)return 45;
    for(int x=2;x<W-2;++x){
     // Three-neighbor mean keeps stationary single-code dither holes from
     // being misread as individual disconnected bright lobes.
     int local=excess[x-1]+excess[x]+excess[x+1];
     int strong=local>=std::max(3,(peak*3+3)/4);strongRuns+=strong&&!previous;previous=strong;
    }
    // Adaptive edge-strip boundaries occur at 384/24 physical pixels. A stationary one-code
    // threshold can differ, but no visible phase step is permitted.
    int phaseStep=0;
    if(d>=24)for(int k=1;k<24;++k){int x=int(std::ceil(double(k)*W/24.));phaseStep=std::max(phaseStep,std::abs(excess[x]-excess[x-1]));}
    if(phaseStep>std::max(2,peak/10))return 49;
    double radius=std::sqrt(moment/sum);
    fprintf(stderr,"OUTER_RADIAL_PROFILE format=%d side=%d distance=%d radius=%.3f mass=%.0f peak=%d runs=%d phaseStep=%d\n",format,int(side),d,radius,sum,peak,strongRuns,phaseStep);
    if(radius<=0.||radius+1.<prior||strongRuns>2)return 46;prior=radius;
    if(!side){horizontal[index]=radius;if(format==0)referenceRGB[index]=radius;}else if(std::abs(radius-horizontal[index])>std::max(3.,horizontal[index]*.25))return 48;++index;
   }
   if(prior<20.)return 47;
   }
  }
  radialSide=false;sourceW=W;sourceH=H;GX=8;GY=6;
  if(!remaining&&(!source(2,8)||radialPaint(2,true,false,true).isNull()))return 51;
  auto expectedCode=[](double code,double gain){
   const double c=code/255.;
   double l=c<=.04045?c/12.92:std::pow((c+.055)/1.055,2.4);l*=gain*gain*gain;
   return 255.*(l<=.0031308?12.92*l:1.055*std::pow(l,1./2.4)-.055);
  };
  for(int kind:{6,7}){
   if(remaining&&kind==6)continue;
   if(!source(0,kind))return 52;
   std::array<unsigned,3> packedCodes{};
   const auto image=radialPaint(0,true,false,false,1.f,kind==6,&packedCodes),again=radialPaint(0,true);
   if(image.isNull()||image!=again)return 53;
   const std::array<int,3> codes=kind==6?std::array<int,3>{12,12,12}:std::array<int,3>{120,60,24};
   for(int k=0;k<3;++k){
    // Integer arithmetic defines exact neighboring normalized codes;
    // no floating tolerance or arbitrary +/-1 allowance.
    const unsigned numerator=unsigned(codes[k])*1023u;
    const unsigned loCode=numerator/255u,hiCode=(numerator+254u)/255u;
    if(packedCodes[k]<loCode||packedCodes[k]>hiCode){
     fprintf(stderr,"RADIAL_PACKED_UNIFORM_MISMATCH kind=%d channel=%d source=%d measured=%u floor=%u ceil=%u\n",kind,k,codes[k],packedCodes[k],loCode,hiCode);return 64;
    }
   }
   fprintf(stderr,"RADIAL_PACKED_UNIFORM_PASS kind=%d codes=%u,%u,%u\n",kind,packedCodes[0],packedCodes[1],packedCodes[2]);
   double maxBias=0.;std::vector<float> precision;int boundaryProofs=0;
   for(int y=0;y<96;++y){
    double t=(96-y-.5)/96.,tail=std::clamp((t-.55)/.45,0.,1.),gain=1.+(.8*.35-1.)*t*t*(3.-2.*t)+.18*(1.-.8*.35)*tail*tail*(3.-2.*tail);
    std::array<double,3> sums{};std::array<int,3> lo{255,255,255},hi{};
    for(int x=20;x<W-20;++x){auto c=image.pixelColor(x,y);std::array<int,3> actual{c.red(),c.green(),c.blue()};
     if(kind==6&&(actual[0]!=actual[1]||actual[0]!=actual[2]))return 54;
     for(int k=0;k<3;++k){const double pc=packedCodes[k]*255./1023.;
      const double tNear=std::clamp((96-y-.5)/4.,0.,1.);
      const double input=codes[k]+(pc-codes[k])*tNear*tNear*(3.-2.*tNear);
      const double expected=expectedCode(input,gain);
      if(actual[k]<std::floor(expected+1e-5)||actual[k]>std::ceil(expected-1e-5)){
       fprintf(stderr,"RADIAL_PERCEPTUAL_MISMATCH kind=%d x=%d y=%d channel=%d actual=%d expected=%.12f floor=%d ceil=%d raw10=%u direct=%d mixed=%.12f blend=%.12f gain=%.12f\n",kind,x,y,k,actual[k],expected,int(std::floor(expected+1e-5)),int(std::ceil(expected-1e-5)),packedCodes[k],codes[k],input,tNear*tNear*(3.-2.*tNear),gain);
       if(precision.empty()){
        // One extra synthetic high-precision draw only if actual output
        // lands outside the independent double-precision adjacent pair.
        if(radialPaint(0,true,false,false,1.f,false,nullptr,&precision).isNull()||
           precision.size()!=size_t(image.width())*image.height()*4)return 55;
       }
       const double gpu=double(precision[(size_t(image.height()-1-y)*image.width()+x)*4+k])*255.;
       if(!std::isfinite(gpu)||gpu<0.||gpu>255.){
        fprintf(stderr,"RADIAL_PERCEPTUAL_NONFINITE_OR_RANGE x=%d y=%d channel=%d gpu=%.12f\n",x,y,k,gpu);return 55;
       }
       const double integer=std::round(expected),bound=1./128.;
       const int gpuFloor=int(std::floor(gpu)),gpuCeil=int(std::ceil(gpu));
       const bool straddle=(expected<=integer&&gpu>=integer)||(expected>=integer&&gpu<=integer);
       const bool adjacent=actual[k]>=gpuFloor&&actual[k]<=gpuCeil;
       fprintf(stderr,"RADIAL_PERCEPTUAL_PREQUANT kind=%d x=%d y=%d channel=%d gpu=%.12f ideal=%.12f delta=%.12f floor=%d ceil=%d straddle=%d adjacent=%d\n",kind,x,y,k,gpu,expected,std::abs(gpu-expected),gpuFloor,gpuCeil,int(straddle),int(adjacent));
       if(std::abs(gpu-expected)>bound||!straddle||std::abs(expected-integer)>bound||std::abs(gpu-integer)>bound||!adjacent)return 55;
       ++boundaryProofs;
      }
      sums[k]+=actual[k];lo[k]=std::min(lo[k],actual[k]);hi[k]=std::max(hi[k],actual[k]);}
    }
    for(int k=0;k<3;++k){double pc=packedCodes[k]*255./1023.;
     double tNear=std::clamp((96-y-.5)/4.,0.,1.),input=codes[k]+(pc-codes[k])*tNear*tNear*(3.-2.*tNear);
     double expected=expectedCode(input,gain);maxBias=std::max(maxBias,std::abs(sums[k]/(W-40)-expected));
     if(std::abs(expected-std::round(expected))>.20&&lo[k]==hi[k])return 56;}
   }
   if(maxBias>.12)return 57;
   fprintf(stderr,"VID_RADIAL_PERCEPTUAL kind=%d maxBias=%.5f boundaryProofs=%d stable neutral/chromatic adjacent codes PASS\n",kind,maxBias,boundaryProofs);
  }
  // Same source/fit at fractional physical scaling: compare normalized
  // impulse width to the already qualified physical profile.
  if(!source(0,4))return 58;const auto dprBase=radialPaint(0,true,false,false,1.25f);
  if(!source(0,5))return 59;const auto dprOn=radialPaint(0,true,false,false,1.25f),dprOff=radialPaint(0,false,false,false,1.25f);
  if(dprBase.isNull()||dprOn.isNull()||dprOff.isNull())return 60;
  for(int y=120;y<120+360;++y)for(int x=0;x<480;++x)if(dprOn.pixelColor(x,y)!=dprOff.pixelColor(x,y))return 61;
  double last=-1.;int refIndex=0;for(int d:{3,30,98}){double sum=0.,moment=0.;for(int x=0;x<480;++x){int v=std::max(0,dprOn.pixelColor(x,120-d).red()-dprBase.pixelColor(x,120-d).red());double dx=x+.5-240.;sum+=v;moment+=v*dx*dx;}
   if(sum<=0)return 62;double radius=std::sqrt(moment/sum)/1.25;
   if(radius+1.<last||std::abs(radius-referenceRGB[refIndex])>std::max(4.,referenceRGB[refIndex]*.25))return 63;++refIndex;last=radius;fprintf(stderr,"VID_RADIAL_DPR125 distance=%d normalizedRadius=%.3f PASS\n",d,radius);}
  puts(remaining?"VID_RADIAL_GL_REMAINING_PASS":"VID_RADIAL_OUTER_ACTIVE_EDGE_PASS");gl->glDeleteTextures(2,tex);return 0;
 }
 for(bool packed:{true,false})for(int format:{0,1,2}){
  if(!source(format,false))return 9;
  QRect full(0,0,GX,GY),crop(3,2,14,12);
  for(bool blur:{false,true}){
   auto a=sample(format,full,packed,blur),b=sample(format,crop,packed,blur);
   if(a.isNull()||b.isNull())return 10;
   if(qAbs(a.pixelColor(GX/2,GY/2).red()-128)>3)return 21; // alternating source pixels retain area mean
   // Only visible interior is required equal; padding corresponds to
   // six result cells, enough for the exact 10-tap scene kernel.
   for(int y=5;y<=6;++y)for(int x=5;x<=8;++x){
    auto ca=a.pixelColor(crop.x()+x,GY-crop.y()-crop.height()+y),cb=b.pixelColor(x,y);
    if(qAbs(ca.red()-cb.red())>1||qAbs(ca.green()-cb.green())>1||qAbs(ca.blue()-cb.blue())>1)return 11;
   }
  }
  if(!source(format,true))return 12;
  auto flat=sample(format,full,packed,true);if(flat.isNull())return 13;
  for(int y=0;y<flat.height();++y)for(int x=0;x<flat.width();++x){
   const auto c=flat.pixelColor(x,y);
   if(qAbs(c.red()-128)>3||qAbs(c.green()-128)>3||qAbs(c.blue()-128)>3)return 14;
  }
  const auto overlay=sample(format,full,packed,true,1),ambient=sample(format,full,packed,false,2);
  if(overlay.isNull()||ambient.isNull()||qAbs(overlay.pixelColor(80,60).red()-128)>3||
     qAbs(ambient.pixelColor(80,60).red()-128)>3||ambient.pixelColor(80,6).red()<20)return 22;
  // Effect allocation/encoding cannot alter direct video pixels when
  // overlay and margin contribution are disabled.
  QOpenGLFramebufferObject out(QSize(160,90));if(!out.isValid()||!out.bind()||!p.bind())return 15;
  bind(0,tex[0]);if(format)bind(1,tex[1]);p.setUniformValue("videoRect",QVector4D(0,0,1,1));p.setUniformValue("overlayStrength",0.f);p.setUniformValue("ambientStrength",0.f);p.setUniformValue("embeddedEnabled",0);p.setUniformValue("historyPass",0);
  gl->glViewport(0,0,160,90);p.setUniformValue("compactMode",0);vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();p.release();auto original=out.toImage();
  if(!draw(out,0,full,packed,false)||original!=out.toImage())return 16;
  if(!source(format,2))return 23;
  const auto gradient=sample(format,full,packed,false,2);
  if(gradient.isNull()||gradient!=sample(format,full,packed,false,2))return 24;
  // Closing a menu leaves its old geometry in the linked program. Compare
  // the entire frame, including the ambient margin, after deactivation.
  if(!p.bind())return 208;
  const QVector4D stale(0,0,1,1);
  p.setUniformValue(p.u.popupCount,4);
  for(auto location:{p.u.overlayRect,p.u.nestedOverlay1,p.u.nestedOverlay2,p.u.nestedOverlay3,p.u.osdRect,p.u.tooltipRect})
   p.setUniformValue(location,stale);
  p.release();
  if(gradient!=sample(format,full,packed,false,2))return 209;
  if(!p.bind())return 210;
  p.setUniformValue(p.u.popupCount,0);
  for(auto location:{p.u.overlayRect,p.u.osdRect,p.u.tooltipRect})p.setUniformValue(location,QVector4D());
  p.release();
  // A stale nested panel must not mask the video under a smaller stack.
  if(!source(format,0))return 211;
  const auto collapsed=sample(format,full,packed,true,3);
  if(!p.bind())return 212;
  for(auto location:{p.u.nestedOverlay1,p.u.nestedOverlay2,p.u.nestedOverlay3})p.setUniformValue(location,QVector4D());
  p.release();
  if(collapsed.isNull()||collapsed!=sample(format,full,packed,true,3))return 213;
  int previous=-1,lo=255,hi=0;
  for(int x=10;x<150;++x){auto c=gradient.pixelColor(x,6);
   if(qMax(qAbs(c.red()-c.green()),qAbs(c.red()-c.blue()))>1||
      (previous>=0&&(c.red()<previous-3||c.red()>previous+10)))return 25;
   previous=c.red();lo=qMin(lo,previous);hi=qMax(hi,previous);}
  if(hi-lo<15)return 26;
  // Large footprint uses nine bounded spatial taps. One-pixel source
  // edge translation must not produce a large resultant brightness jump.
  edgeOffset=0;if(!source(format,3))return 27;
  const auto edgeA=sample(format,full,packed,true);
  edgeOffset=1;if(!source(format,3))return 28;
  const auto edgeB=sample(format,full,packed,true);
  if(edgeA.isNull()||edgeB.isNull())return 29;
  int edgeDelta=0;
  for(int y=0;y<GY;++y)for(int x=0;x<GX;++x)
   edgeDelta=qMax(edgeDelta,qAbs(edgeA.pixelColor(x,y).red()-edgeB.pixelColor(x,y).red()));
  if(edgeDelta>12){fprintf(stderr,"large-bin edge shift max=%d\n",edgeDelta);return 30;}
  // Exact small odd-size bins: independent integer source area mean,
  // including unequal adjacent scene partitions and vertical video flip.
  sourceW=95;sourceH=67;
  if(!source(format,0))return 31;
  const auto small=sample(format,full,packed,false);if(small.isNull())return 32;
  int smallMax=0;
  for(int y=0;y<GY;++y)for(int x=0;x<GX;++x){
   const int cx=x,cy=GY-1-y;
   const int x0=cx*sourceW/GX,x1=(cx+1)*sourceW/GX;
   const int y0=sourceH-(cy+1)*sourceH/GY,y1=sourceH-cy*sourceH/GY;
   int sum=0,count=0;
   for(int sy=y0;sy<y1;++sy)for(int sx=x0;sx<x1;++sx){sum+=format?((sx+sy)&1?216:36):((sx+sy)&1?230:26);++count;}
   if(!count)return 33;
   smallMax=qMax(smallMax,qAbs(int(qRound(double(sum)/count))-small.pixelColor(x,y).red()));
  }
  if(smallMax>3){fprintf(stderr,"small exact-bin max=%d\n",smallMax);return 34;}
  sourceW=W;sourceH=H;
  fprintf(stderr,"COMPACT_EFFECTS format=%d packed=%d large 9-tap/checker edge=%d small exact=%d, padded crop seam, stationary neutral gradient, original video unchanged PASS\n",format,int(packed),edgeDelta,smallMax);
 }
 gl->glDeleteTextures(2,tex);return 0;
}

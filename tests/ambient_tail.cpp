// Focused real production shader tail comparison, synthetic RGB only.
// Uses the same edge ping-pong and presentation shader, no player/media/audio.
#include "../ui/ambient_temporal.hpp"
#include <QGuiApplication>
#include <QOffscreenSurface>
#include <QOpenGLContext>
#include <QOpenGLExtraFunctions>
#include <QOpenGLFramebufferObject>
#include <QOpenGLShaderProgram>
#include <QOpenGLVertexArrayObject>
#include <QFile>
#include <QImage>
#include <QVector2D>
#include <QVector4D>
#include <algorithm>
#include <array>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <memory>
#include <vector>
#include <utility>
int main(int argc,char**argv){
 QGuiApplication app(argc,argv);
 const bool gles=qEnvironmentVariableIsSet("MYVID_SHADER_GLES");QSurfaceFormat fmt;
 if(gles){fmt.setRenderableType(QSurfaceFormat::OpenGLES);fmt.setVersion(3,0);}
 else{fmt.setRenderableType(QSurfaceFormat::OpenGL);fmt.setProfile(QSurfaceFormat::CoreProfile);fmt.setVersion(3,3);}
 QOpenGLContext ctx;ctx.setFormat(fmt);
 if(!ctx.create()||ctx.isOpenGLES()!=gles||ctx.format().majorVersion()<3||(!gles&&ctx.format().majorVersion()==3&&ctx.format().minorVersion()<3))return 1;
 QOffscreenSurface surface;surface.setFormat(ctx.format());surface.create();if(!surface.isValid()||!ctx.makeCurrent(&surface))return 2;
 auto*gl=ctx.extraFunctions();const char*renderer=(const char*)gl->glGetString(GL_RENDERER);
 if(!renderer||!std::strstr(renderer,"llvmpipe"))return 3;
 fprintf(stderr,"TAIL_CONTEXT_API %s %d.%d\n",gles?"GLES":"GL",ctx.format().majorVersion(),ctx.format().minorVersion());
 auto read=[&](const char* name){QFile f(name);if(!f.open(QIODevice::ReadOnly))return QByteArray();auto code=f.readAll();if(gles)code.replace("#version 330 core","#version 300 es\nprecision highp float;\nprecision highp int;");return code;};
 auto frag=read(":/native_video.frag");frag.insert(frag.indexOf('\n')+1,"#define MYVID_PRESENTATION_ONLY 1\n#define MYVID_NEUTRAL_COLOR 1\n");
 auto old=frag;
 const QByteArray changed="return original+.18*(1.-endGain)*broad*smoothstep(.55,1.,t);";
 if(old.count(changed)!=1)return 4;
 old.replace(changed,"return original;");
 QOpenGLShaderProgram now,previous;
 for(const auto& pair:std::array<std::pair<QOpenGLShaderProgram*,QByteArray>,2>{{{&now,frag},{&previous,old}}}){
  if(!pair.first->addShaderFromSourceCode(QOpenGLShader::Vertex,read(":/native_video.vert"))||
     !pair.first->addShaderFromSourceCode(QOpenGLShader::Fragment,pair.second)||!pair.first->link()||!pair.first->bind()){
   fprintf(stderr,"TAIL_SHADER_ERROR %s\n",qPrintable(pair.first->log()));return 5;
  }
  auto&p=*pair.first;
  p.setUniformValue("rgbFrame",0);p.setUniformValue("planeY",0);p.setUniformValue("planeUV",1);p.setUniformValue("planeV",2);
  p.setUniformValue("backdrop",3);p.setUniformValue("bitmapSubtitle",4);p.setUniformValue("stackUi",5);p.setUniformValue("stackResult",6);p.setUniformValue("ambientGrid",7);p.setUniformValue("ambientScratch",8);p.setUniformValue("embeddedState",9);
  p.setUniformValue("pixelLayout",0);p.setUniformValue("sourceTenBit",0);p.setUniformValue("flipVideo",1);
  p.setUniformValue("sourceRect",QVector4D(0,0,1,1));p.setUniformValue("outputQuantization",1.f/255);
  p.setUniformValue("compactMode",1);p.setUniformValue("ambientHistoryMissing",1);
  p.setUniformValue("overlayStrength",0.f);p.setUniformValue("subtitleVisible",0);p.setUniformValue("preserveMargins",0);
  p.release();
 }
 constexpr int SW=64,SH=128,W=256,PictureH=512,Depth=24,Wide=96;
 QOpenGLFramebufferObjectFormat rgba;rgba.setInternalTextureFormat(GL_RGBA8);
 QOpenGLFramebufferObject a(82,4,rgba),b(82,4,rgba);
 if(!a.isValid()||!b.isValid())return 6;
 QOpenGLVertexArrayObject vao;if(!vao.create())return 7;
 GLuint input=0;gl->glGenTextures(1,&input);
 auto bind=[&](int unit,GLuint t){gl->glActiveTexture(GL_TEXTURE0+unit);gl->glBindSampler(unit,0);gl->glBindTexture(GL_TEXTURE_2D,t);};
 auto filter=[&](int unit,GLuint t){bind(unit,t);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);};
 gl->glDisable(GL_BLEND);gl->glDisable(GL_SCISSOR_TEST);gl->glDisable(GL_DITHER);gl->glDisable(GL_DEPTH_TEST);gl->glPixelStorei(GL_UNPACK_ALIGNMENT,1);
 auto smooth=[](double t){t=std::clamp(t,0.,1.);return t*t*(3.-2.*t);};
 auto gain=[&](double t,double extent,bool late){double broad=smooth((extent-12.)/84.),end=.8*(.90+(.35-.90)*broad);return 1.+(end-1.)*smooth(t)+(late?.18*(1.-end)*broad*smooth((t-.55)/.45):0.);};
 auto code=[](double c,double g){c/=255.;double l=(c<=.04045?c/12.92:std::pow((c+.055)/1.055,2.4))*g*g*g;return 255.*(l<=.0031308?12.92*l:1.055*std::pow(l,1./2.4)-.055);};
 for(double extent:{12.,48.,96.,300.}){double p=1.;for(int i=0;i<=10000;++i){double n=gain(i/10000.,extent,true);if(n>p+1e-12)return 8;p=n;}}
 const std::array<std::array<int,3>,3> colors{{{24,24,24},{120,60,24},{210,105,95}}};
 for(bool embedded:{false,true})for(int kind=0;kind<(embedded?3:5);++kind){
  const int margin=kind==3?12:Wide,height=embedded?PictureH:PictureH+2*margin;
  const auto rgb=kind==3?colors[2]:kind==4?std::array<int,3>{0,0,0}:colors[kind];std::vector<unsigned char> pixels(SW*SH*4);
  for(int y=0;y<SH;++y)for(int x=0;x<SW;++x){auto at=(y*SW+x)*4;bool black=embedded&&(y<Depth||y>=SH-Depth);for(int c=0;c<3;++c)pixels[at+c]=black?0:rgb[c];pixels[at+3]=255;}
  filter(0,input);gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA8,SW,SH,0,GL_RGBA,GL_UNSIGNED_BYTE,pixels.data());
  const QVector4D fit=embedded?QVector4D(0,0,1,1):QVector4D(0,float(margin)/height,1,float(PictureH)/height);
  auto geometry=[&](QOpenGLShaderProgram&p){p.setUniformValue("videoRect",fit);p.setUniformValue("targetPixels",QVector2D(W,height));};
  // Actual pass8 produces uniform color strip. For embedded bars, complete
  // the normal 24-frame detector state before presentation.
  int cur=0;bool valid=false;
  int frames=embedded?24:1;
  for(int i=0;i<frames;++i){
   auto&dst=cur?b:a;auto&prior=cur?a:b;if(!dst.bind()||!now.bind())return 9;
   bind(0,input);if(valid)filter(9,prior.texture());else bind(9,0);
   geometry(now);now.setUniformValue("historyPass",8);now.setUniformValue("externalEdgeAxis",embedded?0:1);now.setUniformValue("embeddedEnabled",0);now.setUniformValue("embeddedPreviousValid",valid?1:0);now.setUniformValue("edgeHistoryAlpha",1.f);now.setUniformValue("edgeHistoryFastAlpha",1.f);now.setUniformValue("edgeHistoryLevels",255.f);
   gl->glViewport(0,0,82,4);vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();now.release();
   if(gl->glGetError()!=GL_NO_ERROR)return 10;cur=1-cur;valid=true;
  }
  auto&last=cur?a:b;if(!last.bind())return 11;
  if(embedded){std::array<unsigned char,4> state{};gl->glReadPixels(0,0,1,1,GL_RGBA,GL_UNSIGNED_BYTE,state.data());if(state[0]!=Depth||state[1]!=0||state[2]!=24)return 12;}
  std::array<unsigned char,4> stored{};gl->glReadPixels(5,0,1,1,GL_RGBA,GL_UNSIGNED_BYTE,stored.data());
  for(int c=0;c<3;++c)if(stored[c]!=rgb[c])return 13;
  QOpenGLFramebufferObject out(W,height,rgba);if(!out.isValid())return 14;
  auto paint=[&](QOpenGLShaderProgram&p,bool enabled){
   if(!out.bind()||!p.bind())return QImage();
   bind(0,input);filter(9,last.texture());geometry(p);
   p.setUniformValue("historyPass",0);p.setUniformValue("externalEdgeReady",embedded?0:1);
   p.setUniformValue("embeddedEnabled",embedded&&enabled?1:0);p.setUniformValue("ambientStrength",!embedded&&enabled?.8f:0.f);
   gl->glViewport(0,0,W,height);vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();p.release();if(gl->glGetError()!=GL_NO_ERROR)return QImage();
   return out.toImage();
  };
  const auto prior=paint(previous,true),actual=paint(now,true),off=paint(now,false),repeat=paint(now,true);
  if(prior.isNull()||actual.isNull()||off.isNull()||actual!=repeat)return 15;
  // Never alter the original active raster; old/new identical throughout
  // first 55% of either margin, even where embedded edge interpolation
  // contains nonzero active video and remains ineligible for ambience.
  for(int y=0;y<height;++y)for(int x=0;x<W;++x){
   bool active=y>=margin&&y<height-margin;
   if(active&&(actual.pixelColor(x,y)!=off.pixelColor(x,y)||actual.pixelColor(x,y)!=prior.pixelColor(x,y)))return 16;
   if(!active){double d=(y<margin?margin-y-.5:y-(height-margin)+.5);if(d/margin<=.55&&actual.pixelColor(x,y)!=prior.pixelColor(x,y))return 17;}
  }
  if(kind>=3){
   if(actual!=prior)return 25;
   if(kind==4&&actual!=off)return 26;
   fprintf(stderr,"TAIL_UNCHANGED kind=%d narrow_or_black PASS\n",kind);continue;
  }
  double maxBias=0.,prevMean=1e6;double oldEnd=0.,newEnd=0.;
  for(int y=0;y<margin;++y){
   double t=(margin-y-.5)/margin;if(t<=.55)continue;
   std::array<double,3> sums{},oldSums{};std::array<int,3> lo{255,255,255},hi{};
   for(int x=8;x<W-8;++x){
    auto a=actual.pixelColor(x,y),o=prior.pixelColor(x,y);std::array<int,3> ac{a.red(),a.green(),a.blue()},oc{o.red(),o.green(),o.blue()};
    if(kind==0&&(ac[0]!=ac[1]||ac[1]!=ac[2]))return 18;
    for(int c=0;c<3;++c){if(ac[c]<oc[c])return 19;lo[c]=std::min(lo[c],ac[c]);hi[c]=std::max(hi[c],ac[c]);sums[c]+=ac[c];oldSums[c]+=oc[c];}
   }
   for(int c=0;c<3;++c){
    double ideal=code(rgb[c],gain(t,margin,true)),oldIdeal=code(rgb[c],gain(t,margin,false));
    double mean=sums[c]/(W-16),oldMean=oldSums[c]/(W-16);
    maxBias=std::max({maxBias,std::abs(mean-ideal),std::abs(oldMean-oldIdeal)});
    // Strict adjacent-code dither: single-code span, with independently
    // bounded mean. Tiny float threshold crossings cannot create bands.
    if(hi[c]-lo[c]>1||lo[c]<std::floor(ideal-1./128.)||hi[c]>std::ceil(ideal+1./128.))return 20;
    if(std::abs(ideal-std::round(ideal))>.20&&hi[c]==lo[c])return 21;
   }
   if(y==0){oldEnd=oldSums[0]/(W-16);newEnd=sums[0]/(W-16);}
   // Iterate from far edge inward: mean increases monotonically up to
   // fixed spatial dither variation (single-code means never jump).
   const double mean=sums[0]/(W-16);
   if(y&&mean+.12<prevMean)return 22;prevMean=mean;
  }
  if(maxBias>.12||newEnd<=oldEnd+.5){fprintf(stderr,"TAIL_ERROR bias=%.5f end=%.5f->%.5f\n",maxBias,oldEnd,newEnd);return 23;}
  fprintf(stderr,"TAIL_PROFILE embedded=%d kind=%d maxBias=%.5f endpoint=%.5f->%.5f near55_active_exact stationary_adjacent PASS\n",int(embedded),kind,maxBias,oldEnd,newEnd);
 }
 // Actual production RGB10 strip, adaptive response, and detector
 // continuation. Use the same tiny two targets and a constant source
 // (not a full-frame history). Source has exact 8-bit codes.
 QOpenGLFramebufferObjectFormat packedFmt;packedFmt.setInternalTextureFormat(GL_RGB10_A2);
 QOpenGLFramebufferObject ta(82,4,packedFmt),tb(82,4,packedFmt);
 if(!ta.isValid()||!tb.isValid())return 27;
 for(auto*f:{&ta,&tb,&a,&b}){if(!f->bind())return 28;for(GLenum c:{GL_FRAMEBUFFER_ATTACHMENT_RED_SIZE,GL_FRAMEBUFFER_ATTACHMENT_GREEN_SIZE,GL_FRAMEBUFFER_ATTACHMENT_BLUE_SIZE}){GLint bits=0;gl->glGetFramebufferAttachmentParameteriv(GL_FRAMEBUFFER,GL_COLOR_ATTACHMENT0,c,&bits);if(bits!=(f->format().internalTextureFormat()==GL_RGB10_A2?10:8))return 29;}}
 bool tvalid=false;int tcur=0;
 auto upload=[&](int value,bool embedded,int depth=24){
  std::vector<unsigned char> data(SW*SH*4);
  for(int y=0;y<SH;++y)for(int x=0;x<SW;++x){auto at=(y*SW+x)*4;const int v=embedded&&(y<depth||y>=SH-depth)?0:value;for(int c=0;c<3;++c)data[at+c]=v;data[at+3]=255;}
  filter(0,input);gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA8,SW,SH,0,GL_RGBA,GL_UNSIGNED_BYTE,data.data());
  return gl->glGetError()==GL_NO_ERROR;
 };
 struct Obs{int value,depth,confidence;};
 auto advance=[&](bool embedded,double dt,bool reset,bool packed=true,QOpenGLFramebufferObject* retained=nullptr,bool restartColors=false,QOpenGLFramebufferObject* targetOverride=nullptr)->Obs{
  if(reset)tvalid=false;
  auto&dst=targetOverride?*targetOverride:(packed?(tcur?tb:ta):(tcur?b:a));
  auto&src=retained?*retained:(packed?(tcur?ta:tb):(tcur?a:b));
  if((tvalid&&dst.texture()==src.texture())||!dst.bind()||!now.bind())return {-1,-1,-1};
  bind(0,input);if(tvalid)filter(9,src.texture());else bind(9,0);
  now.setUniformValue("videoRect",embedded?QVector4D(0,0,1,1):QVector4D(0,float(Wide)/(PictureH+2*Wide),1,float(PictureH)/(PictureH+2*Wide)));
  now.setUniformValue("targetPixels",QVector2D(W,embedded?PictureH:PictureH+2*Wide));
  now.setUniformValue("historyPass",8);now.setUniformValue("externalEdgeAxis",embedded?0:1);now.setUniformValue("embeddedEnabled",0);now.setUniformValue("embeddedPreviousValid",tvalid?1:0);
  auto rate=ambient_temporal::rates(dt,tvalid&&!restartColors);now.setUniformValue("edgeHistoryAlpha",rate.slow);now.setUniformValue("edgeHistoryFastAlpha",rate.fast);now.setUniformValue("edgeHistoryLevels",dst.format().internalTextureFormat()==GL_RGB10_A2?1023.f:255.f);
  gl->glViewport(0,0,82,4);vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();now.release();
  Obs result{};
  if(packed){
   GLuint raw=0,state=0;gl->glReadPixels(5,0,1,1,GL_RGBA,GL_UNSIGNED_INT_2_10_10_10_REV,&raw);
   gl->glReadPixels(0,0,1,1,GL_RGBA,GL_UNSIGNED_INT_2_10_10_10_REV,&state);
   auto byte=[&](int shift){return int((((state>>shift)&1023u)*255u+511u)/1023u);};
   result={int(raw&1023u),byte(0)+256*byte(10),byte(20)};
  }else{
   std::array<unsigned char,4> raw{},state{};
   gl->glReadPixels(5,0,1,1,GL_RGBA,GL_UNSIGNED_BYTE,raw.data());
   gl->glReadPixels(0,0,1,1,GL_RGBA,GL_UNSIGNED_BYTE,state.data());
   result={int(raw[0]),int(state[0])+256*int(state[1]),int(state[2])};
  }
  if(gl->glGetError()!=GL_NO_ERROR)return {-1,-1,-1};
  tcur=1-tcur;tvalid=true;
  return result;
 };
 auto expectedStep=[&](int prior,int target,double dt){
  auto rates=ambient_temporal::rates(dt,true);
  double e=std::abs(target-prior)/1023.,w=smooth((e-.04)/.31);
  return prior+(target-prior)*(rates.slow+(rates.fast-rates.slow)*w);
 };
 std::array<double,3> reference{};
 for(int fps:{24,60,120}){
  const double dt=1./fps;if(!upload(204,false))return 30;auto end=advance(false,dt,true);
  if(!upload(51,false))return 31;auto initial=advance(false,dt,true);
  if(end.value<817||end.value>819||initial.value<204||initial.value>205)return 32;
  if(!upload(204,false))return 33;
  int previousCode=initial.value;std::array<double,3> progress{};
  for(int frame=1;frame<=fps;++frame){
   auto next=advance(false,dt,false);
   // Packed target is an adjacent representable code, and the observed
   // recurrence may differ by at most one quantization code plus that
   // target rounding. Reject overshoot, reversal and excess error.
   if(next.value<previousCode||next.value>end.value||std::abs(next.value-expectedStep(previousCode,end.value,dt))>1.5)return 34;
   previousCode=next.value;
   for(int j=0;j<3;++j)if(frame==fps*(j==0?1:j==1?2:4)/4)progress[j]=double(next.value-initial.value)/(end.value-initial.value);
  }
  if(progress[0]<.70||progress[0]>.90||progress[1]<.89||progress[1]>.99||progress[2]<.94||progress[2]>1.)return 35;
  if(fps==24)reference=progress;else for(int i=0;i<3;++i)if(std::abs(progress[i]-reference[i])>.035)return 36;
  // Same tiny change must remain monotone, never sparkle or oscillate.
  if(!upload(205,false))return 37;int old=previousCode;
  for(int i=0;i<fps/4;++i){auto v=advance(false,dt,false);if(v.value<old||v.value>823)return 38;old=v.value;}
  if(!upload(51,false))return 39;auto reset=advance(false,dt,true);if(reset.value!=initial.value)return 40;
  fprintf(stderr,"TAIL_TEMPORAL_RATE fps=%d progress250=%.5f progress500=%.5f progress1000=%.5f reset_low_code PASS\n",fps,progress[0],progress[1],progress[2]);
 }
 // Actual 8/10-bit attachment codes, not a float-only recurrence. A
 // constant target that differs by a single code must settle immediately;
 // a broad transition to/from literal black must converge at every cadence.
 auto uploadCode=[&](int code,bool packed){
  filter(0,input);
  if(packed){
   const GLuint v=GLuint(code)|(GLuint(code)<<10)|(GLuint(code)<<20)|(3u<<30);
   std::vector<GLuint> data(SW*SH,v);
   gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RGB10_A2,SW,SH,0,GL_RGBA,GL_UNSIGNED_INT_2_10_10_10_REV,data.data());
  }else{
   std::vector<unsigned char> data(SW*SH*4,static_cast<unsigned char>(code));
   for(int i=3;i<int(data.size());i+=4)data[i]=255;
   gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA8,SW,SH,0,GL_RGBA,GL_UNSIGNED_BYTE,data.data());
  }
  return gl->glGetError()==GL_NO_ERROR;
 };
 for(bool packed:{false,true})for(int fps:{24,60,120}){
  const int levels=packed?1023:255,initial=levels/5;
  const double dt=1./fps;
  if(!uploadCode(initial,packed)||advance(false,dt,true,packed).value!=initial)return 56;
  for(int target:{initial+1,initial,initial-1,initial}){
   if(!uploadCode(target,packed))return 57;
   for(int frame=0;frame<3;++frame)if(advance(false,dt,false,packed).value!=target)return 58;
  }
  int from=initial;
  for(int target:{0,initial,0,levels,levels-1,levels,0}){
   if(!uploadCode(target,packed))return 59;
   int prior=from;
   for(int frame=0;frame<fps*4;++frame){
    const int next=advance(false,dt,false,packed).value;
    if(target>from?(next<prior||next>target):(next>prior||next<target))return 60;
    if(prior!=target&&next==prior)return 61;
    prior=next;
   }
   if(prior!=target)return 62;
   for(int frame=0;frame<3;++frame)if(advance(false,dt,false,packed).value!=target)return 63;
   from=target;
  }
  fprintf(stderr,"TAIL_TEMPORAL_CONVERGED bits=%d fps=%d adjacent_up_down_black_exact_stationary PASS\n",packed?10:8,fps);
 }
 // Exercise the same ownership predicates as NativeSurface on actual
 // FBOs: retire a retained RGB10 proof only after successful RGBA8 resume,
 // allocate one missing spare without replacing the authoritative new readSlot.
 std::array<std::unique_ptr<QOpenGLFramebufferObject>,2> edgeBuffers;
 unsigned readSlot=0,allocations=0;bool ready=false;
 auto fillSpare=[&](bool packed){
  if(edgeBuffers[0]&&edgeBuffers[1])return true;
  for(unsigned i=0;i<2;++i){
   if(ambient_temporal::preserveReadSlot(ready,bool(edgeBuffers[i]),i,readSlot))continue;
   edgeBuffers[i]=std::make_unique<QOpenGLFramebufferObject>(82,4,packed?packedFmt:rgba);
   ++allocations;
   if(!edgeBuffers[i]->isValid()||!edgeBuffers[i]->bind())return false;
   for(GLenum c:{GL_FRAMEBUFFER_ATTACHMENT_RED_SIZE,GL_FRAMEBUFFER_ATTACHMENT_GREEN_SIZE,GL_FRAMEBUFFER_ATTACHMENT_BLUE_SIZE}){
    GLint bits=0;gl->glGetFramebufferAttachmentParameteriv(GL_FRAMEBUFFER,GL_COLOR_ATTACHMENT0,c,&bits);
    if(bits!=(packed?10:8))return false;
   }
   filter(9,edgeBuffers[i]->texture());
  }
  return gl->glGetError()==GL_NO_ERROR;
 };
 if(!fillSpare(true)||allocations!=2||!upload(51,true))return 64;
 for(int i=0;i<24;++i){
  const unsigned write=1-readSlot;
  auto proof=advance(true,1./120.,i==0,true,edgeBuffers[readSlot].get(),false,edgeBuffers[write].get());
  if(proof.depth!=Depth||proof.confidence!=i+1)return 65;
  readSlot=write;ready=true;
 }
 edgeBuffers[1-readSlot].reset(); // hidden state holds only its known readSlot proof
 const auto oldId=edgeBuffers[readSlot]->texture();
 if(!edgeBuffers[readSlot]->bind())return 66;
 GLuint oldCode=0,oldProof=0;gl->glReadPixels(5,0,1,1,GL_RGBA,GL_UNSIGNED_INT_2_10_10_10_REV,&oldCode);
 gl->glReadPixels(0,0,1,1,GL_RGBA,GL_UNSIGNED_INT_2_10_10_10_REV,&oldProof);
 if(!fillSpare(false)||allocations!=3||edgeBuffers[readSlot]->texture()!=oldId||!upload(204,true))return 67;
 const unsigned write=1-readSlot;
 auto resumed=advance(true,1./120.,false,false,edgeBuffers[readSlot].get(),true,edgeBuffers[write].get());
 if(resumed.value!=204||resumed.depth!=Depth||resumed.confidence!=24||!edgeBuffers[readSlot]->bind())return 68;
 GLuint heldCode=0,heldProof=0;gl->glReadPixels(5,0,1,1,GL_RGBA,GL_UNSIGNED_INT_2_10_10_10_REV,&heldCode);
 gl->glReadPixels(0,0,1,1,GL_RGBA,GL_UNSIGNED_INT_2_10_10_10_REV,&heldProof);
 if(oldCode!=heldCode||oldProof!=heldProof||gl->glGetError()!=GL_NO_ERROR)return 69;
 readSlot=write;const auto resumedId=edgeBuffers[readSlot]->texture();
 if(!ambient_temporal::retireOldSpare(true,false,true,edgeBuffers[1-readSlot]->format().internalTextureFormat()!=edgeBuffers[readSlot]->format().internalTextureFormat()))return 70;
 edgeBuffers[1-readSlot].reset(); // exactly the production after-success branch
 if(!fillSpare(false)||allocations!=4||edgeBuffers[readSlot]->texture()!=resumedId||edgeBuffers[1-readSlot]->texture()==resumedId)return 71;
 for(int target:{204,203,204}){if(!upload(target,true))return 72;
  for(int frame=0;frame<4;++frame){
   const unsigned next=1-readSlot;
   if(!fillSpare(false)||allocations!=4||edgeBuffers[readSlot]->texture()==edgeBuffers[next]->texture())return 73;
   auto current=advance(true,1./120.,false,false,edgeBuffers[readSlot].get(),false,edgeBuffers[next].get());
   if(current.value!=target||current.depth!=Depth||current.confidence!=24)return 74;
   readSlot=next;
  }
 }
 if(ambient_temporal::retireOldSpare(true,false,true,false)||ambient_temporal::retireOldSpare(false,false,true,true)||
    !ambient_temporal::retireOldSpare(true,true,false,false)||ambient_temporal::preserveReadSlot(false,true,0,0))return 75;
 puts("TAIL_TEMPORAL_MIXED_RGB10_TO_RGBA8 held_unchanged resumed_read_preserved_distinct_spare_no_jitter PASS");
 if(!upload(51,true))return 41;
 Obs admitted{};for(int i=0;i<24;++i){admitted=advance(true,1./60.,i==0);if(admitted.depth!=Depth||admitted.confidence!=i+1)return 42;}
 if(admitted.value<204||admitted.value>205)return 43;
 if(!upload(204,true))return 44;auto eased=advance(true,1./60.,false);
 if(eased.depth!=Depth||eased.confidence!=24||eased.value<=admitted.value||eased.value>=817||
    std::abs(eased.value-expectedStep(admitted.value,818,1./60.))>1.5)return 45;
 // Contradict the established 24-row border with a new symmetric 16-row
 // border. The new state is confidence one even though the strip pass
 // could still contain old-depth colors. Exercise actual presentation,
 // not merely the detector bytes: genuine black remains exactly original.
 QOpenGLFramebufferObject temporalOut(W,PictureH,rgba);
 if(!temporalOut.isValid())return 52;
 auto temporalPaint=[&](bool enabled){
  if(!temporalOut.bind()||!now.bind())return QImage();
  bind(0,input);filter(9,(tcur?ta:tb).texture());
  now.setUniformValue("videoRect",QVector4D(0,0,1,1));
  now.setUniformValue("targetPixels",QVector2D(W,PictureH));
  now.setUniformValue("historyPass",0);now.setUniformValue("externalEdgeReady",0);
  now.setUniformValue("embeddedEnabled",enabled?1:0);now.setUniformValue("ambientStrength",0.f);
  gl->glViewport(0,0,W,PictureH);vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();now.release();
  if(gl->glGetError()!=GL_NO_ERROR)return QImage();
  return temporalOut.toImage();
 };
 if(!upload(204,true,16))return 46;auto contrary=advance(true,1./60.,false);
 if(contrary.depth!=16||contrary.confidence!=1)return 47;
 const auto shiftedOn=temporalPaint(true),shiftedOff=temporalPaint(false);
 if(shiftedOn.isNull()||shiftedOff.isNull()||shiftedOn!=shiftedOff||shiftedOff.pixelColor(W/2,4).red()!=0)return 53;
 if(!upload(153,true))return 48;
 Obs fresh{};for(int i=0;i<24;++i){fresh=advance(true,1./60.,false);if(fresh.depth!=Depth||fresh.confidence!=i+1)return 49;}
 if(fresh.value<613||fresh.value>615)return 50;
 const auto freshOn=temporalPaint(true),freshOff=temporalPaint(false);
 if(freshOn.isNull()||freshOff.isNull()||freshOn==freshOff||freshOff.pixelColor(W/2,4).red()!=0||freshOn.pixelColor(W/2,4).red()<=0)return 54;
 for(int y=Wide;y<PictureH-Wide;++y)for(int x=0;x<W;++x)if(freshOn.pixelColor(x,y)!=freshOff.pixelColor(x,y))return 55;
 auto blank=advance(true,1./60.,true);if(blank.confidence!=1||blank.value!=0)return 51;
 fprintf(stderr,"TAIL_TEMPORAL_EMBEDDED same_depth=%d->%d shifted24to16_no_flash fresh_admission=%d reset PASS\n",admitted.value,eased.value,fresh.value);
 // Numeric source proof for true zero: uniform RGB scaling never adds light.
 for(double extent:{12.,96.})for(double t:{0.,.55,.75,1.})if(code(0.,gain(t,extent,true))!=0.)return 24;
 gl->glDeleteTextures(1,&input);
 puts("VID69_TAIL_SOFTWARE_PASS");return 0;
}

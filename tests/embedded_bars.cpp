// Synthetic exact source QRC shader test only; no player/media/audio/network.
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
#include <QVector3D>
#include <QVector4D>
#include <QMatrix3x3>
#include <cstdio>
#include <cstring>
#include <vector>
#include <array>
#include <cmath>
#include <algorithm>
int main(int argc,char** argv){
 QGuiApplication app(argc,argv);QSurfaceFormat fmt;
 if(qEnvironmentVariableIsSet("MYVID_SHADER_GLES")){fmt.setRenderableType(QSurfaceFormat::OpenGLES);fmt.setVersion(3,0);}
 else{fmt.setRenderableType(QSurfaceFormat::OpenGL);fmt.setProfile(QSurfaceFormat::CoreProfile);fmt.setVersion(3,3);}
 QOpenGLContext ctx;ctx.setFormat(fmt);const bool gles=qEnvironmentVariableIsSet("MYVID_SHADER_GLES");if(!ctx.create()||ctx.isOpenGLES()!=gles||ctx.format().majorVersion()<3||(!gles&&ctx.format().majorVersion()==3&&ctx.format().minorVersion()<3))return 1;
 QOffscreenSurface surface;surface.setFormat(ctx.format());surface.create();if(!surface.isValid()||!ctx.makeCurrent(&surface))return 2;
 auto* gl=ctx.extraFunctions();const char* renderer=(const char*)gl->glGetString(GL_RENDERER);if(!renderer||!std::strstr(renderer,"llvmpipe"))return 3;
 auto read=[&](const char* path){QFile f(path);if(!f.open(QIODevice::ReadOnly))return QByteArray();auto code=f.readAll();if(ctx.isOpenGLES())code.replace("#version 330 core","#version 300 es\nprecision highp float;\nprecision highp int;");return code;};
 QOpenGLShaderProgram p;auto frag=read(":/native_video.frag");frag.insert(frag.indexOf('\n')+1,"#define MYVID_PRESENTATION_ONLY 1\n#define MYVID_NEUTRAL_COLOR 1\n");
 if(!p.addShaderFromSourceCode(QOpenGLShader::Vertex,read(":/native_video.vert"))||!p.addShaderFromSourceCode(QOpenGLShader::Fragment,frag)||!p.link()||!p.bind()){fprintf(stderr,"%s\n",qPrintable(p.log()));return 4;}
 p.setUniformValue("rgbFrame",0);p.setUniformValue("planeY",0);p.setUniformValue("planeUV",1);p.setUniformValue("planeV",2);
 p.setUniformValue("backdrop",3);p.setUniformValue("bitmapSubtitle",4);p.setUniformValue("stackUi",5);p.setUniformValue("stackResult",6);p.setUniformValue("ambientGrid",7);p.setUniformValue("ambientScratch",8);p.setUniformValue("embeddedState",9);
 constexpr int W=192,H=128;
 gl->glUniform2i(p.uniformLocation("framePixels"),W,H);
 p.setUniformValue("flipVideo",1);p.setUniformValue("sourceRect",QVector4D(0,0,1,1));p.setUniformValue("videoRect",QVector4D(0,0,1,1));p.setUniformValue("targetPixels",QVector2D(W,H));p.setUniformValue("backdropTexel",QVector2D(.25f,.333333f));p.setUniformValue("outputQuantization",1.f/255);p.release();
 QOpenGLFramebufferObjectFormat rgba;rgba.setInternalTextureFormat(GL_RGBA8);
 QOpenGLFramebufferObjectFormat rgb10;rgb10.setInternalTextureFormat(GL_RGB10_A2);
 QOpenGLFramebufferObject a(82,4,rgba),b(82,4,rgba),pa(82,4,rgb10),pb(82,4,rgb10),out(W,H,rgba);
 if(!a.isValid()||!b.isValid()||!pa.isValid()||!pb.isValid()||!out.isValid())return 5;
 bool packed=true;
 for(auto* f:{&pa,&pb}){if(!f->bind())return 5;for(GLenum channel:{GL_FRAMEBUFFER_ATTACHMENT_RED_SIZE,GL_FRAMEBUFFER_ATTACHMENT_GREEN_SIZE,GL_FRAMEBUFFER_ATTACHMENT_BLUE_SIZE}){GLint bits=0;gl->glGetFramebufferAttachmentParameteriv(GL_FRAMEBUFFER,GL_COLOR_ATTACHMENT0,channel,&bits);if(bits!=10)return 5;}}
 // All 8-bit state values recover from normalized 10-bit attachment
 // rounding (alpha is never used for depth or confidence).
 for(unsigned v=0;v<256;++v)if((((v*1023u+127u)/255u)*255u+511u)/1023u!=v)return 18;
 QOpenGLVertexArrayObject vao;if(!vao.create())return 6;
 GLuint tex[2];gl->glGenTextures(2,tex);
 auto bind=[&](int n,GLuint t){gl->glActiveTexture(GL_TEXTURE0+n);gl->glBindSampler(n,0);gl->glBindTexture(GL_TEXTURE_2D,t);};
 auto filter=[&](int n,GLuint t){bind(n,t);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);};
 gl->glDisable(GL_BLEND);gl->glDisable(GL_SCISSOR_TEST);gl->glDisable(GL_DITHER);gl->glDisable(GL_DEPTH_TEST);gl->glPixelStorei(GL_UNPACK_ALIGNMENT,1);
 enum Scene{Top,Side,Dark,NearBlack,Asymmetric,Noisy,Burned,Shifted,ImpulseBase,Impulse,ChromaTop,ChromaSide,SameDepthLuma};
 int format=0;std::array<int,2> expectedDepth{},priorDepth{},priorConfidence{},expectedChroma{},priorChroma{};
 auto upload=[&](Scene scene){
  expectedDepth={0,0};expectedChroma={0,0};
  if(scene==Top||scene==Burned||scene==ImpulseBase||scene==Impulse)expectedDepth[0]=16;
  if(scene==Shifted)expectedDepth[0]=24;
  if(scene==Side)expectedDepth[1]=24;
  const bool chroma=scene==ChromaTop||scene==ChromaSide;
  const bool side=scene==Side||scene==ChromaSide;
  if(scene==ChromaTop){expectedDepth[0]=15;expectedChroma[0]=1;}
  if(scene==ChromaSide){expectedDepth[1]=23;expectedChroma[1]=1;}
  if(scene==SameDepthLuma)expectedDepth[0]=15;

  std::vector<unsigned char> luma(W*H);
  for(int y=0;y<H;++y)for(int x=0;x<W;++x){
   const int top=scene==Shifted?24:scene==SameDepthLuma?15:16;
   bool black=side?(x<24||x>=W-24):(y<top||y>=H-(scene==Asymmetric?32:top));
   int value=black?16:chroma?95:180;
   if(scene==ImpulseBase||scene==Impulse){
    value=black?16:70;
    if(scene==Impulse&&x>=W/2-1&&x<W/2+1&&y>=16&&y<18)value=235;
   }
   if(scene==Dark)value=16;if(scene==NearBlack)value=black?16:19;
   if(scene==Noisy&&black)value=22;
   // Sparse burned text avoids detector sample columns, but never qualifies
   // for per-pixel replacement. Source y maps to top/bottom symmetrically.
   if(scene==Burned&&x>=0&&x<3&&y>=5&&y<8)value=235;
   luma[y*W+x]=value;
  }
  // Centered 4:2:0 chroma tent bleeds into the black-luma row
  // immediately outside an even native edge. CSS half-intensity green
  // approximate BT.709 limited-range codes, matching the native failure.
  std::vector<unsigned char> uv8(W*H/2,128);
  if(chroma)for(int cy=0;cy<H/2;++cy)for(int cx=0;cx<W/2;++cx){
   bool active=side?(cx>=12&&cx<W/2-12):(cy>=8&&cy<H/2-8);
   if(active){uv8[(cy*(W/2)+cx)*2]=85;uv8[(cy*(W/2)+cx)*2+1]=77;}
  }
  if(!p.bind())return false;
  p.setUniformValue("pixelLayout",format?1:0);p.setUniformValue("sourceTenBit",format==2?1:0);p.release();
  filter(0,tex[0]);
  if(format==0){
   std::vector<unsigned char> rgb(W*H*4);
   for(size_t i=0;i<luma.size();++i){auto v=luma[i];rgb[i*4]=v==16?0:v==180?210:unsigned(v-16);rgb[i*4+1]=v==16?0:v==180?105:unsigned(v-16);rgb[i*4+2]=v==16?0:v==180?95:unsigned(v-16);rgb[i*4+3]=255;}
   gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA8,W,H,0,GL_RGBA,GL_UNSIGNED_BYTE,rgb.data());
  }else{
   if(format==1){
    gl->glTexImage2D(GL_TEXTURE_2D,0,GL_R8,W,H,0,GL_RED,GL_UNSIGNED_BYTE,luma.data());filter(1,tex[1]);gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RG8,W/2,H/2,0,GL_RG,GL_UNSIGNED_BYTE,uv8.data());
   }else{
    std::vector<unsigned short> y(W*H),uv(W*H/2);for(size_t i=0;i<y.size();++i)y[i]=unsigned(luma[i])*256u;for(size_t i=0;i<uv.size();++i)uv[i]=unsigned(uv8[i])*256u;
    gl->glTexImage2D(GL_TEXTURE_2D,0,GL_R16,W,H,0,GL_RED,GL_UNSIGNED_SHORT,y.data());filter(1,tex[1]);gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RG16,W/2,H/2,0,GL_RG,GL_UNSIGNED_SHORT,uv.data());
   }
   if(!p.bind())return false;constexpr float kr=.2126f,kb=.0722f,kg=1-kr-kb;const float m[]={1,0,2*(1-kr),1,-2*kb*(1-kb)/kg,-2*kr*(1-kr)/kg,1,2*(1-kb),0};p.setUniformValue("yuvMatrix",QMatrix3x3(m));float storage=format==2?65535.f:255.f,unit=format==2?256.f:1.f;
   p.setUniformValue("yuvOffset",QVector3D(16*unit/storage,128*unit/storage,128*unit/storage));p.setUniformValue("yuvScale",QVector3D(storage/(219*unit),storage/(224*unit),storage/(224*unit)));p.release();
  }
  return gl->glGetError()==GL_NO_ERROR;
 };
 int current=0;bool valid=false;
 auto detect=[&](int frames){
  for(int i=0;i<frames;++i){
   auto& target=packed?(current?pa:pb):(current?a:b);auto& previous=packed?(current?pb:pa):(current?b:a);
   if(!target.bind()||!p.bind())return false;
   bind(0,tex[0]);if(format)bind(1,tex[1]);if(valid)filter(9,previous.texture());else bind(9,0);
   gl->glViewport(0,0,82,4);p.setUniformValue("historyPass",8);p.setUniformValue("externalEdgeAxis",0);p.setUniformValue("embeddedEnabled",0);p.setUniformValue("embeddedPreviousValid",valid?1:0);p.setUniformValue("edgeHistoryAlpha",1.f);p.setUniformValue("edgeHistoryFastAlpha",1.f);p.setUniformValue("edgeHistoryLevels",packed?1023.f:255.f);vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();p.release();
   if(gl->glGetError()!=GL_NO_ERROR)return false;
   if(!valid){priorDepth={0,0};priorConfidence={0,0};priorChroma={0,0};}
   std::array<unsigned,8> state{};
   if(packed){std::array<GLuint,2> raw{};gl->glReadPixels(0,0,2,1,GL_RGBA,GL_UNSIGNED_INT_2_10_10_10_REV,raw.data());
    for(int k=0;k<2;++k){for(int c=0;c<3;++c)state[k*4+c]=(((raw[k]>>(10*c))&1023u)*255u+511u)/1023u;state[k*4+3]=(raw[k]>>30)*85u;}
   }else{std::array<unsigned char,8> raw{};gl->glReadPixels(0,0,2,1,GL_RGBA,GL_UNSIGNED_BYTE,raw.data());std::copy(raw.begin(),raw.end(),state.begin());}
   if(gl->glGetError()!=GL_NO_ERROR)return false;
   for(int k=0;k<2;++k){int depth=state[k*4]+256*state[k*4+1],confidence=state[k*4+2];
    int flag=state[k*4+3]==255?1:0;
    int expected=expectedDepth[k],want=expected?(priorDepth[k]==expected&&priorChroma[k]==expectedChroma[k]?std::min(24,priorConfidence[k]+1):1):0;
    if(depth!=expected||confidence!=want||flag!=expectedChroma[k]||state[k*4+3]!=unsigned(flag*255)){fprintf(stderr,"detector state mismatch packed=%d axis=%d depth=%d/%d confidence=%d/%d flag=%d/%d\n",int(packed),k,depth,expected,confidence,want,flag,expectedChroma[k]);return false;}
    priorDepth[k]=depth;priorConfidence[k]=confidence;priorChroma[k]=flag;
   }
   current=1-current;valid=true;
  }
  return true;
 };
 auto paint=[&](bool enabled){
  if(!out.bind()||!p.bind())return QImage();
  bind(0,tex[0]);if(format)bind(1,tex[1]);if(valid)filter(9,(packed?(current?pb:pa):(current?b:a)).texture());else bind(9,0);
  gl->glViewport(0,0,W,H);p.setUniformValue("historyPass",0);p.setUniformValue("externalEdgeReady",0);p.setUniformValue("embeddedEnabled",enabled&&valid?1:0);vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();p.release();
  if(gl->glGetError()!=GL_NO_ERROR)return QImage();
  return out.toImage();
 };
 auto embeddedImpulse=[&]{
  valid=false;if(!upload(ImpulseBase)||!detect(24))return false;
  const auto base=paint(true);
  if(!upload(Impulse)||!detect(1))return false;
  const auto direct=paint(false),filled=paint(true);if(base.isNull()||direct.isNull()||filled.isNull())return false;
  for(int y=16;y<H-16;++y)for(int x=0;x<W;++x)if(direct.pixelColor(x,y)!=filled.pixelColor(x,y))return false;
  double prior=-1.;
  for(int d:{2,7,13}){
   double sum=0.,moment=0.;int peak=0,previous=0,strongRuns=0;
   std::array<int,W> excess{};
   for(int x=0;x<W;++x){
    int delta=std::max(0,filled.pixelColor(x,16-d).red()-base.pixelColor(x,16-d).red());excess[x]=delta;
    const double dx=x+.5-W*.5;sum+=delta;moment+=delta*dx*dx;peak=std::max(peak,delta);
   }
   if(sum<=0||peak<=0)return false;
   for(int delta:excess){int strong=delta>=std::max(2,(peak+3)/4);strongRuns+=strong&&!previous;previous=strong;}
   double radius=std::sqrt(moment/sum);
   fprintf(stderr,"EMBEDDED_RADIAL_PROFILE format=%d distance=%d radius=%.3f mass=%.0f peak=%d runs=%d\n",format,d,radius,sum,peak,strongRuns);
   if(radius<=0.||radius+1.<prior||strongRuns>2)return false;prior=radius;
  }
  return prior>4.;
 };
 // Focus only the native chroma-leakage reference regression when
 // requested. Existing impulse and classifier gates remain unchanged.
 if(qEnvironmentVariableIsSet("MYVID_EMBEDDED_CHROMA_REFERENCE_ONLY")){
  for(bool usePacked:{true,false}){packed=usePacked;
   for(format=1;format<=2;++format){
    if(!embeddedImpulse())return 17; // no loss of real edge luma impulses
    for(Scene scene:{ChromaTop,ChromaSide}){
     valid=false;if(!upload(scene)||!detect(23))return 19;
     const auto before=paint(true),beforeOff=paint(false);
     if(before.isNull()||beforeOff.isNull()||before!=beforeOff)return 19;
     if(!detect(1))return 20;
     const auto direct=paint(false),filled=paint(true);if(direct.isNull()||filled.isNull())return 21;
     const bool side=scene==ChromaSide;
     // Sample both opposite margins at mid-depth. Half-intensity green
     // must be continued from actual contrasting luma, not chroma bleed.
     for(int k=0;k<2;++k){
      const auto c=side?filled.pixelColor(k?W-12:11,H/2):filled.pixelColor(W/2,k?H-8:7);
      if(c.green()<70||c.green()-std::max(c.red(),c.blue())<60)return 22;
      fprintf(stderr,"EMBEDDED_CHROMA_REFERENCE format=%d packed=%d axis=%d side=%d rgb=%d,%d,%d depth=%d flag=1\n",format,int(packed),int(side),k,c.red(),c.green(),c.blue(),expectedDepth[side?1:0]);
     }
     for(int y=0;y<H;++y)for(int x=0;x<W;++x){
      const bool preserved=side?(x>=23&&x<W-23):(y>=15&&y<H-15);
      if(preserved&&direct.pixelColor(x,y)!=filled.pixelColor(x,y))return 23;
     }
     // Same numerical depth, but genuine luma at the edge rather than
     // chroma leakage. A flag contradiction must immediately suppress
     // old strip output until the newly classified frame is admitted.
     if(!side){
      if(!upload(SameDepthLuma)||!detect(1))return 24;
      const auto contradictory=paint(true),contradictoryOff=paint(false);
      if(contradictory.isNull()||contradictoryOff.isNull()||contradictory!=contradictoryOff||!detect(23))return 24;
     }
    }
   }
  }
  puts("VID_EMBEDDED_CHROMA_REFERENCE_PASS");gl->glDeleteTextures(2,tex);return 0;
 }
 for(bool usePacked:{true,false}){
 packed=usePacked;
 for(format=0;format<(packed?3:1);++format){
  if(!embeddedImpulse())return 17;
  for(Scene scene:{Top,Side,Dark,NearBlack,Asymmetric,Noisy,Burned}){
   valid=false;if(!upload(scene)||!detect(23))return 7;
   auto disabled=paint(false),before=paint(true);if(disabled.isNull()||before!=disabled)return 8;
   if(!detect(1))return 9;auto enabled=paint(true);
   if(enabled.isNull())return 10;
   bool shouldFill=scene==Top||scene==Side||scene==Burned;
   if(!shouldFill&&enabled!=disabled)return 11;
   if(shouldFill){
    if((scene==Side?enabled.pixelColor(7,H/2):enabled.pixelColor(W/2,7)).red()<20)return 12;
    for(int y=0;y<H;++y)for(int x=0;x<W;++x){
     bool picture=scene==Side?(x>=24&&x<W-24):(y>=16&&y<H-16);
     if((picture||disabled.pixelColor(x,y).red()>0)&&enabled.pixelColor(x,y)!=disabled.pixelColor(x,y))return 13;
    }
   }
  }
  valid=false;if(!upload(Top)||!detect(24)||!upload(Shifted)||!detect(1))return 14;
  if(paint(true)!=paint(false))return 15; // contradictory frame resets confidence immediately
  valid=false;if(!upload(Top)||!detect(24)||!upload(Dark)||!detect(1)||paint(true)!=paint(false))return 16;
  fprintf(stderr,"EMBEDDED_BARS format=%d packed=%d stable symmetric top/side, dark/nearblack/asym/noise failclosed, burned text preserved, disable/reset PASS\n",format,int(packed));
 }
 }
 puts("VID_RADIAL_EMBEDDED_STATE_ROUNDTRIP_PASS");
 gl->glDeleteTextures(2,tex);return 0;
}

#include <smallthingz/myvid/subtitle_label.hpp>
using smallthingz::myvid::SubtitleLabel;
#include <QApplication>
#include <QImage>
#include <cstdio>

static QImage draw(SubtitleLabel& label){
 const auto dpr=label.devicePixelRatioF();QImage img(label.size()*dpr,QImage::Format_ARGB32_Premultiplied);img.setDevicePixelRatio(dpr);img.fill(Qt::transparent);
 QPainter p(&img);label.render(&p,QPoint(),QRegion(),QWidget::DrawChildren);return img;
}
struct Count{int solidBlack=0,white=0,alpha=0,red=0,blue=0;QRect bounds;};
static Count count(const QImage& image){
 Count c;for(int y=0;y<image.height();++y)for(int x=0;x<image.width();++x){
  const auto p=image.pixelColor(x,y);if(!p.alpha())continue;++c.alpha;c.bounds|=QRect(x,y,1,1);
  c.solidBlack+=p.alpha()>200&&p.red()<24&&p.green()<24&&p.blue()<24;
  c.white+=p.alpha()>200&&p.red()>230&&p.green()>230&&p.blue()>230;
  c.red+=p.alpha()>200&&p.red()>180&&p.green()<80&&p.blue()<80;
  c.blue+=p.alpha()>200&&p.red()<80&&p.green()<80&&p.blue()>180;
 }
 return c;
}
int main(int argc,char**argv){
 QApplication app(argc,argv);QWidget host;host.resize(640,600);host.show();SubtitleLabel label(&host);auto f=app.font();f.setPixelSize(34);f.setBold(true);f.setItalic(true);label.setFont(f);
 // Latin ascenders/descenders, explicit newline, combining marks, bidi,
 // wrap and fallback glyphs exercise the actual Qt shaping path.
 label.setText(QString::fromUtf8("Hgj Å e\xCC\x81\nمرحبًا שלום 字\nWrapped words across a narrow line"));
 label.resize(320,290);label.show();app.processEvents();
 if(label.outlineWidth()!=1.5||label.outlineColor()!=Qt::black||label.captionBackground().alpha()!=0)return 1;
 const auto initial=draw(label);const auto a=count(initial);
 label.appearance(Qt::white,Qt::transparent,Qt::black,0);const auto off=draw(label);const auto b=count(off);
 label.appearance(Qt::white,Qt::transparent,Qt::black,3);const auto thick=draw(label);const auto c=count(thick);
 if(a.solidBlack<40||b.solidBlack!=0||c.solidBlack<=a.solidBlack||a.white<b.white*.85||c.white<b.white*.85||b.white<500||a.alpha<=b.alpha||c.alpha<=a.alpha)return 2;
 // Every black outline component must hug an original shaped glyph pixel.
 // A shifted baseline/RTL run or a detached second-line stroke fails here.
 const int reach=qCeil(3*initial.devicePixelRatio());int near=0;
 for(int y=0;y<initial.height();++y)for(int x=0;x<initial.width();++x){
  const auto p=initial.pixelColor(x,y);if(p.alpha()<=200||p.red()>=24||p.green()>=24||p.blue()>=24)continue;
  bool found=false;for(int yy=qMax(0,y-reach);!found&&yy<=qMin(off.height()-1,y+reach);++yy)
   for(int xx=qMax(0,x-reach);xx<=qMin(off.width()-1,x+reach);++xx)if(off.pixelColor(xx,yy).alpha()>30){found=true;break;}
  near+=found;
 }
 if(near<a.solidBlack*.95)return 7;
 // Shapes must stay clear of the edges with a maximum-width stroke.
 label.appearance(Qt::white,Qt::transparent,Qt::black,5);const auto maxOutline=draw(label);const auto d=count(maxOutline);
 if(d.bounds.left()<=0||d.bounds.top()<=0||d.bounds.right()>=maxOutline.width()-1||d.bounds.bottom()>=maxOutline.height()-1)return 3;
 label.appearance(Qt::red,Qt::transparent,Qt::blue,1.5);const auto colored=count(draw(label));if(colored.red<200||colored.blue<40||colored.white>0)return 4;
 QColor bg(17,40,90,123);label.appearance(Qt::white,bg,Qt::black,1.5);const auto translucent=draw(label);
 const auto margin=translucent.pixelColor(translucent.width()/2,2*translucent.devicePixelRatio());
 if(qAbs(margin.alpha()-123)>1||qAbs(margin.red()-17)>2||qAbs(margin.green()-40)>2||qAbs(margin.blue()-90)>2)return 5;
 label.appearance(Qt::white,Qt::transparent,Qt::black,1.5);
 label.setText(QString::fromUtf8("AV e\xCC\x81 👩🏽‍💻 שלום"));label.adjustSize();
 const auto cold=draw(label);app.processEvents();const auto beforeHide=draw(label);
 // Verify color glyph pixels (when the system has a color fallback) are
 // unchanged by the outline and no glyph advance changes on re-layout.
 label.appearance(Qt::white,Qt::transparent,Qt::black,0);const auto emojiOff=draw(label);
 auto colorful=[](QColor p){return p.alpha()>180&&qMax(p.red(),qMax(p.green(),p.blue()))-qMin(p.red(),qMin(p.green(),p.blue()))>45;};
 int colors=0,matched=0;
 for(int y=0;y<emojiOff.height();++y)for(int x=0;x<emojiOff.width();++x)if(colorful(emojiOff.pixelColor(x,y))){
  ++colors;const auto a=emojiOff.pixelColor(x,y),b=beforeHide.pixelColor(x,y);
  matched+=qMax(qAbs(a.red()-b.red()),qMax(qAbs(a.green()-b.green()),qAbs(a.blue()-b.blue())))<=3;
 }
 if(colors&&matched<colors*.95)return 9;
 label.appearance(Qt::white,Qt::transparent,Qt::black,1.5);const auto warm=draw(label);label.hide();label.show();app.processEvents();const auto afterHide=draw(label);
 // Qt can round hinting/AA coverage slightly after a cold font cache,
 // but must retain identical geometry and solid fill, never a shifted run.
 const auto sameShape=[&](const QImage& x,const QImage& y){
  const auto a=count(x),b=count(y);if(x.size()!=y.size()||a.bounds!=b.bounds||qAbs(a.white-b.white)>qMax(2,a.white/100)||qAbs(a.solidBlack-b.solidBlack)>qMax(2,a.solidBlack/100))return false;
  int big=0;for(int yy=0;yy<x.height();++yy)for(int xx=0;xx<x.width();++xx){const auto l=x.pixelColor(xx,yy),r=y.pixelColor(xx,yy);const int delta=qMax(qAbs(l.alpha()-r.alpha()),qMax(qAbs(l.red()-r.red()),qMax(qAbs(l.green()-r.green()),qAbs(l.blue()-r.blue()))));big+=delta>16;}
  return big==0;
 };
 if(!sameShape(cold,beforeHide)||!sameShape(warm,afterHide)){fprintf(stderr,"Subtitle hide/resume changed glyph geometry or solid fill\n");return 6;}
 label.setMaximumWidth(240);label.setMaximumHeight(600);label.setText(QStringLiteral("Wrapped subtitle with descenders gjp and tall glyphs AW.\r\nSecond caption line."));label.adjustSize();
 const auto naturalImage=draw(label);const auto natural=count(naturalImage);
 if(natural.white<200||natural.bounds.left()<=0||natural.bounds.top()<=0||natural.bounds.right()>=naturalImage.width()-1||natural.bounds.bottom()>=naturalImage.height()-1){fprintf(stderr,"Natural wrapping clipped %d,%d %dx%d image %dx%d\n",natural.bounds.x(),natural.bounds.y(),natural.bounds.width(),natural.bounds.height(),naturalImage.width(),naturalImage.height());return 8;}
 fprintf(stderr,"Subtitle outline PASS DPR %.2f black off/default/thick %d/%d/%d white %d/%d/%d\n",label.devicePixelRatioF(),b.solidBlack,a.solidBlack,c.solidBlack,b.white,a.white,c.white);
}

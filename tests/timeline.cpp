#include "../ui/controls.hpp"
#include <cassert>
#include <thread>
#include <chrono>
using namespace std::chrono_literals;
int main(int argc,char**argv){
 QApplication app(argc,argv);Timeline t;t.resize(814,20);t.setDuration(10);
 // A ten-second video retains microseconds, not ten coarse slider jumps.
 t.setPositionSeconds(1.23456789);assert(std::abs(t.displayedSeconds()-1.23456789)<1e-8);
 const auto tick=t.sliderForSeconds(1.23456789);assert(std::abs(t.secondsForSlider(tick)-1.23456789)<1e-7);
 t.setPlaybackSample(2.0,true,2.2);std::this_thread::sleep_for(20ms);
 assert(t.displayedSeconds()>2.02&&t.displayedSeconds()<2.3);
 t.setPositionSeconds(3.123456789);std::this_thread::sleep_for(20ms);
 assert(std::abs(t.displayedSeconds()-3.123456789)<1e-8);
 // A mouse click aligns to frame 35 (23.976 CFR). The wire seek precedes
 // its possibly quantized PTS, but never the previous frame.
 const double fps=24000.0/1001.0; t.setFrameRate(fps,0.001);
 const auto frame=t.sliderForSeconds(35/fps+0.004);
 assert(std::abs(t.secondsForSlider(frame)-35/fps)<1e-10);
 assert(t.seekSecondsForSlider(frame)<=35/fps&&t.seekSecondsForSlider(frame)>34/fps);
 t.setFrameRate(0);assert(std::abs(t.secondsForSlider(frame)-(35/fps+0.004))<1e-7);
 // Actual mouse interaction must emit a frame-aligned seek position.
 t.setFrameRate(24.0,1.0/24000);double released=-1;
 QObject::connect(&t,&QSlider::sliderReleased,&t,[&]{released=t.secondsForSlider(t.sliderPosition());});
 const QPointF point(7.0+800.0*1.234/10.0,10.0);
 QMouseEvent press(QEvent::MouseButtonPress,point,point,Qt::LeftButton,Qt::LeftButton,Qt::NoModifier);
 QApplication::sendEvent(&t,&press);
 QMouseEvent release(QEvent::MouseButtonRelease,point,point,Qt::LeftButton,Qt::NoButton,Qt::NoModifier);
 QApplication::sendEvent(&t,&release);assert(std::abs(released-1.25)<1e-9);
 // The cache has independent painting even behind the played-through area.
 t.setPositionSeconds(5.0);
 auto render=[&]{const auto dpr=t.devicePixelRatioF();QImage img(QSize(qCeil(t.width()*dpr),qCeil(t.height()*dpr)),QImage::Format_ARGB32_Premultiplied);img.setDevicePixelRatio(dpr);img.fill(Qt::transparent);t.render(&img);return img;};
 auto pixel=[](const QImage& img,int x,int y){return img.pixel(qFloor((x+.5)*img.devicePixelRatio()),qFloor((y+.5)*img.devicePixelRatio()));};
 QImage blank=render();t.setCacheWindow(1.25,4.75);QImage retained=render();
 assert(pixel(blank,167,10)!=pixel(retained,167,10));assert(pixel(blank,567,10)==pixel(retained,567,10));
 // Cache occupies the exact track, never a second strip below.
 assert(pixel(blank,167,15)==pixel(retained,167,15));
 t.setCacheWindow(7.0,8.0);QImage moved=render();
 assert(pixel(moved,167,10)==pixel(blank,167,10));
 assert(pixel(moved,607,10)!=pixel(blank,607,10));assert(pixel(moved,607,15)==pixel(blank,607,15));
 t.setCacheWindow(0,0);QImage cleared=render();assert(cleared==blank);
 // Hover reports only a precise time and a useful, qualified cache state.
 QString hover;t.hint=[&](QWidget*,QPoint,const QString& text){hover=text;};
 auto move=[&](double seconds){QPointF point(7+800*seconds/10,10);QMouseEvent event(QEvent::MouseMove,point,point,Qt::NoButton,Qt::NoButton,Qt::NoModifier);QApplication::sendEvent(&t,&event);};
 t.setCacheWindow(1.25,4.75);t.setCacheHint("RAM cache");move(2.0);assert(hover=="0:02.000\nMapped RAM cache (media timestamps)");
 move(6.0);assert(hover=="0:06.000\nOutside mapped cache; location unknown");t.setCacheHint("Reconnecting…");move(6.0);assert(hover=="0:06.000\nReconnecting…");
 t.setCacheWindow(1.25,4.75,true,false);auto fresh=render();
 t.setCacheWindow(1.25,4.75,true,true);t.setCacheHint("Cache sample delayed");auto stale=render();
 assert(pixel(fresh,167,10)!=pixel(stale,167,10));move(2.0);assert(hover=="0:02.000\nCache sample delayed");
 t.setCacheWindow(0,10,false,false);t.setCacheHint("RAM cache");move(2.0);assert(hover=="0:02.000\nCached");
 // Two disjoint timestamp-derived intervals; the playhead at 7.5s
 // is independent of cache geometry. A VBR byte fraction must never
 // paint the middle gap or imply raw retention of an evicted frame.
 t.setPositionSeconds(7.5);t.setCacheWindow(0,0);auto noMap=render();
 std::array<QPair<double,double>,8> mapped{};mapped[0]={1.25,2.5};mapped[1]={7.,8.};
 t.setCacheRanges(mapped,2,true,false);auto mapImage=render();
 assert(pixel(noMap,167,10)!=pixel(mapImage,167,10));
 assert(pixel(noMap,627,10)!=pixel(mapImage,627,10));
 assert(pixel(noMap,407,10)==pixel(mapImage,407,10));
 assert(pixel(noMap,627,15)==pixel(mapImage,627,15));
 t.setCacheHint("RAM cache (mapped timeline)");t.setCurrentPacket(7.4,7.6,1);move(7.5);
 assert(hover=="0:07.500\nMapped RAM cache (media timestamps)\nPlayback packet: source bytes retained");
 t.setCacheRanges(mapped,1,true,false);t.setCurrentPacket(7.4,7.6,2);auto evicted=render();move(7.5);
 assert(pixel(noMap,627,10)==pixel(evicted,627,10));assert(pixel(noMap,607,10)==pixel(evicted,607,10));
 assert(hover=="0:07.500\nOutside mapped cache; location unknown\nPlayback packet: source bytes no longer retained");
 t.setCacheRanges(mapped,0,true,false);t.setCurrentPacket(0,0,0);t.setCacheHint("Cache bytes retained; timeline location unknown");move(7.5);
 assert(hover=="0:07.500\nCache bytes retained; timeline location unknown");
 t.setCacheWindow(0,0);t.setCacheHint({});move(2.0);assert(hover=="0:02.000");
 t.setPlaybackSample(4.0,true,1);std::this_thread::sleep_for(300ms);
 assert(t.displayedSeconds()<=4.251); // no phantom advancement on stale sample
 // One transform also handles narrow tracks and reversed layout.
 for(int width:{1,14,15,31,214,814})for(bool reverse:{false,true}){
  const TimelineTrack g(width,reverse);assert(g.span>=0&&g.x(0)>=0&&g.x(1)<=width);
  if(g.span>0)for(double f:{0.,.125,.5,.875,1.})assert(std::abs(g.fraction(g.x(f))-f)<1e-9);
 }
 t.setPositionSeconds(5.);t.resize(214,20);t.setLayoutDirection(Qt::RightToLeft);
 const auto rtlBlank=render();t.setCacheWindow(2.,4.,false,false);const auto rtlCache=render();
 assert(pixel(rtlBlank,147,10)!=pixel(rtlCache,147,10)); // time 3s
 assert(pixel(rtlBlank,67,10)==pixel(rtlCache,67,10)); // time 7s
 assert(pixel(rtlBlank,147,15)==pixel(rtlCache,147,15));
 t.setCacheHint("RAM cache");
 QPointF rtlPoint(167,10);QMouseEvent rtlMove(QEvent::MouseMove,rtlPoint,rtlPoint,Qt::NoButton,Qt::NoButton,Qt::NoModifier);QApplication::sendEvent(&t,&rtlMove);
 assert(hover=="0:02.000\nCached");
 QMouseEvent rtlPress(QEvent::MouseButtonPress,rtlPoint,rtlPoint,Qt::LeftButton,Qt::LeftButton,Qt::NoModifier);QApplication::sendEvent(&t,&rtlPress);
 QMouseEvent rtlRelease(QEvent::MouseButtonRelease,rtlPoint,rtlPoint,Qt::LeftButton,Qt::NoButton,Qt::NoModifier);QApplication::sendEvent(&t,&rtlRelease);
 assert(std::abs(released-2.)<1e-9);
 t.setInvertedAppearance(true);QPointF ltrPoint(47,10);QMouseEvent invertPress(QEvent::MouseButtonPress,ltrPoint,ltrPoint,Qt::LeftButton,Qt::LeftButton,Qt::NoModifier);QApplication::sendEvent(&t,&invertPress);
 QMouseEvent invertRelease(QEvent::MouseButtonRelease,ltrPoint,ltrPoint,Qt::LeftButton,Qt::NoButton,Qt::NoModifier);QApplication::sendEvent(&t,&invertRelease);
 assert(std::abs(released-2.)<1e-9);
 // Equal clock boxes reserve the longest possible signed display at
 // 0.3× for the entire source, so no digit/mode/speed change can resize.
 const auto mono=timelineClockFont(app.font());const QFontMetricsF fm(mono);
 assert(std::abs(fm.horizontalAdvance("1111")-fm.horizontalAdvance("8888"))<.01);
 const auto shortFmt=TimelineClockFormat::forSource(10);
 assert(shortFmt.text(1.)=="0:01.000"&&shortFmt.text(2.)=="0:02.000");
 const auto minuteFmt=TimelineClockFormat::forSource(120);
 assert(minuteFmt.text(59.)=="0:59"&&minuteFmt.text(60.)=="1:00");
 const auto hourFmt=TimelineClockFormat::forSource(7261);
 assert(hourFmt.text(3599.)=="00:59:59"&&hourFmt.text(3600.)=="01:00:00");
 assert(TimelineClockFormat::forSource(1800).hours); // slow remaining can exceed one hour
 for(double duration:{10.,120.,900.,1800.,7261.,360000.}){
  const auto f=TimelineClockFormat::forSource(duration);const int width=f.width(mono);
  for(double rate:{.3,.5,1.,2.,4.})for(double at:{0.,1.,duration/2,duration}){
   const auto right=QStringLiteral("−")+f.text((duration-at)/rate);
   assert(fm.horizontalAdvance(right)+12<=width+.01);
  }
 }
 return 0;
}

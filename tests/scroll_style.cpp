#include <smallthingz/thin_scroll_style.hpp>
using smallthingz::ThinScrollStyle;
using smallthingz::installThinScrollStyle;
#include <cstdio>
#include <cstdlib>

class ProbeBar final:public QScrollBar {
public:
 using QScrollBar::QScrollBar;
 using QScrollBar::initStyleOption;
};
static void require(bool good,const char* reason){if(!good){fprintf(stderr,"SCROLL_STYLE FAIL %s\n",reason);std::exit(1);}}
static QColor sample(ProbeBar& bar,const QColor& background,const QColor& foreground){
 auto palette=bar.palette();palette.setColor(QPalette::Window,background);palette.setColor(QPalette::WindowText,foreground);bar.setPalette(palette);
 QStyleOptionSlider opt;bar.initStyleOption(&opt);
 const auto thumb=bar.style()->subControlRect(QStyle::CC_ScrollBar,&opt,QStyle::SC_ScrollBarSlider,&bar);
 QImage image(bar.size(),QImage::Format_ARGB32_Premultiplied);image.fill(background);
 QPainter painter(&image);bar.style()->drawComplexControl(QStyle::CC_ScrollBar,&opt,&painter,&bar);painter.end();
 return image.pixelColor(thumb.center());
}
int main(int argc,char** argv){
 QApplication app(argc,argv);installThinScrollStyle(app);
 app.setStyleSheet("QListWidget{background:palette(base);color:palette(text);border:1px solid palette(mid);}");
 QListWidget list;list.resize(180,120);for(int i=0;i<30;++i)list.addItem(QString::number(i));list.show();app.processEvents();
 require(list.verticalScrollBar()->isVisible()&&list.verticalScrollBar()->width()==6,"native list scrollbar extent");
 for(auto orientation:{Qt::Vertical,Qt::Horizontal}){
  ProbeBar bar(orientation);bar.setRange(0,200);bar.setPageStep(35);bar.setValue(70);
  bar.resize(orientation==Qt::Vertical?QSize(6,180):QSize(180,6));bar.show();app.processEvents();
  require(bar.style()->pixelMetric(QStyle::PM_ScrollBarExtent,nullptr,&bar)==6,"logical extent");
  for(auto direction:{Qt::LeftToRight,Qt::RightToLeft}){
   bar.setLayoutDirection(direction);QStyleOptionSlider opt;bar.initStyleOption(&opt);
   auto* style=bar.style();
   const auto thumb=style->subControlRect(QStyle::CC_ScrollBar,&opt,QStyle::SC_ScrollBarSlider,&bar);
   require(bar.rect().contains(thumb)&&!thumb.isEmpty(),"thumb confined to rail");
   require(style->hitTestComplexControl(QStyle::CC_ScrollBar,&opt,thumb.center(),&bar)==QStyle::SC_ScrollBarSlider,"thumb hit");
   for(auto sub:{QStyle::SC_ScrollBarSubPage,QStyle::SC_ScrollBarAddPage}){
    const auto page=style->subControlRect(QStyle::CC_ScrollBar,&opt,sub,&bar);
    require(!page.isEmpty()&&style->hitTestComplexControl(QStyle::CC_ScrollBar,&opt,page.center(),&bar)==sub,"page hit");
   }
   require(style->subControlRect(QStyle::CC_ScrollBar,&opt,QStyle::SC_ScrollBarAddLine,&bar).isEmpty(),"no invisible line arrows");
  }
  bar.setLayoutDirection(Qt::LeftToRight);
  QStyleOptionSlider opt;bar.initStyleOption(&opt);
  const auto at=bar.style()->subControlRect(QStyle::CC_ScrollBar,&opt,QStyle::SC_ScrollBarSlider,&bar).center();
  const auto end=at+(orientation==Qt::Vertical?QPoint(0,20):QPoint(20,0));const auto before=bar.value();
  QMouseEvent press(QEvent::MouseButtonPress,at,bar.mapToGlobal(at),Qt::LeftButton,Qt::LeftButton,Qt::NoModifier);
  QMouseEvent move(QEvent::MouseMove,end,bar.mapToGlobal(end),Qt::NoButton,Qt::LeftButton,Qt::NoModifier);
  QMouseEvent release(QEvent::MouseButtonRelease,end,bar.mapToGlobal(end),Qt::LeftButton,Qt::NoButton,Qt::NoModifier);
  QApplication::sendEvent(&bar,&press);QApplication::sendEvent(&bar,&move);QApplication::sendEvent(&bar,&release);
  require(bar.value()!=before,"native drag moves real value");
  const auto dark=sample(bar,QColor(24,27,30),QColor(252,252,252));
  const auto light=sample(bar,QColor(232,234,236),QColor(30,33,36));
  require(dark.lightness()>60&&light.lightness()<205,"live palette contrast");
  bar.setRange(0,0);bar.resize(orientation==Qt::Vertical?QSize(6,10):QSize(10,6));bar.initStyleOption(&opt);
  require(bar.rect().contains(bar.style()->subControlRect(QStyle::CC_ScrollBar,&opt,QStyle::SC_ScrollBarSlider,&bar)),"tiny zero-range geometry");
 }
 printf("SCROLL_STYLE PASS extent=6 DPR=%.2f native drag and live palette\n",list.devicePixelRatioF());
}

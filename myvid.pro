QT += widgets openglwidgets concurrent dbus
CONFIG += c++17 release
CONFIG -= debug
TEMPLATE = app
TARGET = myvid
SOURCES += ui/main.cpp
LIBS += -L$$PWD/target/release -lmyvid -lmpv -ldl -lpthread -lm
PRE_TARGETDEPS += $$PWD/target/release/libmyvid.a
QMAKE_CXXFLAGS_RELEASE -= -O2
QMAKE_CXXFLAGS_RELEASE += -O3 -march=native -flto
QMAKE_LFLAGS_RELEASE += -flto -Wl,--gc-sections

RESOURCES += packaging/myvid.qrc

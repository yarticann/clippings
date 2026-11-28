using System;
using System.Drawing;
using System.Runtime.InteropServices;
using System.Windows.Forms;

// Native layered surface: pixels are initialized before the window is ever shown.
// Windows composites this single solid-color surface with the already rendered live page.
sealed class NativeFadeCurtain : IDisposable
{
    [StructLayout(LayoutKind.Sequential)]
    struct POINT { public int X, Y; public POINT(int x,int y){X=x;Y=y;} }
    [StructLayout(LayoutKind.Sequential)]
    struct SIZE { public int X, Y; public SIZE(int x,int y){X=x;Y=y;} }
    [StructLayout(LayoutKind.Sequential, Pack=1)]
    struct BLEND { public byte Operation, Flags, Alpha, Format; }
    [StructLayout(LayoutKind.Sequential)]
    struct BITMAPINFO {
        public uint Size; public int Width, Height; public ushort Planes, Bits;
        public uint Compression, ImageSize; public int Xppm,Yppm; public uint Used, Important;
    }
    [DllImport("user32.dll",CharSet=CharSet.Unicode,SetLastError=true)]
    static extern IntPtr CreateWindowEx(uint ex,string cls,string name,uint style,int x,int y,int w,int h,IntPtr owner,IntPtr menu,IntPtr instance,IntPtr param);
    [DllImport("user32.dll")] static extern bool DestroyWindow(IntPtr window);
    [DllImport("user32.dll")] static extern bool ShowWindow(IntPtr window,int command);
    [DllImport("user32.dll",SetLastError=true)]
    static extern bool UpdateLayeredWindow(IntPtr window,IntPtr dest,ref POINT position,ref SIZE size,IntPtr source,ref POINT origin,uint key,ref BLEND blend,uint flags);
    [DllImport("gdi32.dll")] static extern IntPtr CreateCompatibleDC(IntPtr dc);
    [DllImport("gdi32.dll")] static extern bool DeleteDC(IntPtr dc);
    [DllImport("gdi32.dll")] static extern IntPtr CreateDIBSection(IntPtr dc,ref BITMAPINFO info,uint usage,out IntPtr bits,IntPtr section,uint offset);
    [DllImport("gdi32.dll")] static extern IntPtr SelectObject(IntPtr dc,IntPtr obj);
    [DllImport("gdi32.dll")] static extern bool DeleteObject(IntPtr obj);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr window);
    IntPtr window,dc,bitmap,previous;
    readonly Rectangle bounds;
    bool disposed;
    double opacity;
    public IntPtr Handle { get { return window; } }
    public bool IsDisposed { get { return disposed; } }
    public bool Visible { get { return window!=IntPtr.Zero && IsWindowVisible(window); } }
    public Rectangle Bounds { get { return bounds; } }
    public Color Color { get; private set; }
    public double Opacity { get { return opacity; } }

    public NativeFadeCurtain(Form owner,Rectangle bounds,Color color)
    {
        this.bounds=bounds; Color=color;
        if(bounds.Width<1 || bounds.Height<1 || (long)bounds.Width*bounds.Height>4000000)
            throw new ArgumentException("Fade surface exceeds budget.");
        try {
            // WS_EX_LAYERED | TRANSPARENT | TOOLWINDOW | NOACTIVATE, WS_POPUP (hidden).
            window=CreateWindowEx(0x080800A0,"STATIC","",0x80000000,bounds.X,bounds.Y,bounds.Width,bounds.Height,
                owner.Handle,IntPtr.Zero,IntPtr.Zero,IntPtr.Zero);
            if(window==IntPtr.Zero) throw new System.ComponentModel.Win32Exception();
            dc=CreateCompatibleDC(IntPtr.Zero);
            var info=new BITMAPINFO{Size=40,Width=bounds.Width,Height=-bounds.Height,Planes=1,Bits=32};
            IntPtr bits;
            bitmap=CreateDIBSection(dc,ref info,0,out bits,IntPtr.Zero,0);
            if(dc==IntPtr.Zero||bitmap==IntPtr.Zero||bits==IntPtr.Zero)throw new System.ComponentModel.Win32Exception();
            previous=SelectObject(dc,bitmap);
            if(previous==IntPtr.Zero||previous==new IntPtr(-1))throw new System.ComponentModel.Win32Exception();
            int argb=unchecked((int)0xff000000)|(color.R<<16)|(color.G<<8)|color.B;
            // Fill a row once; copy into the native DIB. No managed screen-sized bitmap.
            var row=new int[bounds.Width];
            for(int x=0;x<row.Length;x++)row[x]=argb;
            for(int y=0;y<bounds.Height;y++)Marshal.Copy(row,0,IntPtr.Add(bits,y*bounds.Width*4),row.Length);
            SetOpacity(0.92);
        }catch{Dispose();throw;}
    }
    public void Show(){if(!disposed)ShowWindow(window,4);}
    public void SetOpacity(double value)
    {
        if(disposed)return;
        var position=new POINT(bounds.X,bounds.Y);var size=new SIZE(bounds.Width,bounds.Height);
        var origin=new POINT(0,0);var blend=new BLEND{Alpha=(byte)Math.Round(Math.Max(0,Math.Min(1,value))*255),Format=1};
        if(!UpdateLayeredWindow(window,IntPtr.Zero,ref position,ref size,dc,ref origin,0,ref blend,2))
            throw new System.ComponentModel.Win32Exception();
        opacity=value;
    }
    public void Dispose()
    {
        if(disposed)return;disposed=true;
        if(window!=IntPtr.Zero){ShowWindow(window,0);DestroyWindow(window);window=IntPtr.Zero;}
        if(dc!=IntPtr.Zero && previous!=IntPtr.Zero && previous!=new IntPtr(-1))SelectObject(dc,previous);
        if(bitmap!=IntPtr.Zero){DeleteObject(bitmap);bitmap=IntPtr.Zero;}
        if(dc!=IntPtr.Zero){DeleteDC(dc);dc=IntPtr.Zero;}
    }
}

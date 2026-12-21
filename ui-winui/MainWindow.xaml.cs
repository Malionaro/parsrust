using Microsoft.UI.Xaml;
using Windows.Graphics;

namespace ParsRustUI;

public sealed partial class MainWindow : Window
{
    public MainWindow()
    {
        InitializeComponent();

        ExtendsContentIntoTitleBar = true;
        SetTitleBar(AppTitleBar);
        AppWindow.Resize(new SizeInt32(1120, 720));

        RootFrame.Navigate(typeof(MainPage));
    }
}

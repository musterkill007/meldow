#include "Quiescence.h"
#include <cassert>
#include <iostream>

int main() {
    const std::wstring directory = L"C:\\Program Files\\Meldow Workspace";
    const auto roles = {L"meldow.exe", L"meldow-agent.exe", L"meldow-service.exe", L"meldow-crash-collector.exe"};
    for (const auto role : roles) assert(quiescence::product_path(directory, directory + L"\\" + role, roles));
    assert(quiescence::product_path(directory, directory + L"\\MELDOW.EXE", roles));
    assert(!quiescence::product_path(directory, directory + L"\\meldow-update-worker.exe", roles));
    assert(!quiescence::product_path(directory, directory + L"\\maintenance\\meldow.exe", roles));
    assert(!quiescence::product_path(directory, L"C:\\Other\\meldow.exe", roles));
    assert(!quiescence::product_path(directory, L"C:\\Program Files\\Oink\\oink.exe", roles));
    assert(!quiescence::product_path(directory, L"C:\\Users\\tester\\Meldow\\Meldow.exe", roles));
    std::cout << "post_stop_product_role_checks=10\n";
}
